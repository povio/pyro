//! User-interaction semantics: focus, click activation behavior, form
//! submission/reset, keyboard text editing and CDP-style mouse/key input.
//!
//! Hit testing for mouse input uses the faux layout (`layout_api`); no
//! geometry is fabricated here.

use std::rc::Rc;

use pyro_dom::events::TargetKey;
use pyro_dom::forms::InputType;
use pyro_dom::{Dom, NodeId};

use crate::event::{EventCore, EventData, EventInterface};
use crate::page::{FocusTarget, FocusTransition, PageDom};
use crate::target::fire;

pub(crate) fn key_of(page: &PageDom, id: NodeId) -> Option<TargetKey> {
    page.dom.borrow().node_key(id)
}

/// Fires a trusted simple `Event` at `node`. Returns false if canceled.
pub fn fire_simple(page: &Rc<PageDom>, node: NodeId, ty: &str, bubbles: bool, cancelable: bool) -> bool {
    let Some(key) = key_of(page, node) else { return true };
    // An event nobody listens for is not made (`crate::target::unheard`).
    if crate::target::unheard(page, ty) {
        return true;
    }
    let ev = EventCore::trusted(page, EventInterface::Event, ty, bubbles, cancelable);
    fire(page, key, &ev)
}

/// Queues a simple event as a separate task (resource load/error, dialog
/// close). Runs synchronously when no task hook is installed.
pub fn queue_simple(page: &Rc<PageDom>, node: NodeId, ty: &'static str, bubbles: bool, cancelable: bool) {
    let p = page.clone();
    page.post_task(Box::new(move || {
        fire_simple(&p, node, ty, bubbles, cancelable);
    }));
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum InputEventOutcome {
    Unheard,
    Allowed,
    Canceled,
}

fn fire_input_event(
    page: &Rc<PageDom>,
    node: NodeId,
    ty: &str,
    input_type: &str,
    data: Option<&str>,
    cancelable: bool,
) -> bool {
    fire_input_event_outcome(page, node, ty, input_type, data, cancelable) != InputEventOutcome::Canceled
}

fn fire_input_event_outcome(
    page: &Rc<PageDom>,
    node: NodeId,
    ty: &str,
    input_type: &str,
    data: Option<&str>,
    cancelable: bool,
) -> InputEventOutcome {
    let Some(key) = key_of(page, node) else { return InputEventOutcome::Unheard };
    if crate::target::unheard_input(page, ty, key, cancelable, None) {
        return InputEventOutcome::Unheard;
    }
    let ev = EventCore::trusted(page, EventInterface::InputEvent, ty, true, cancelable);
    {
        let mut f = ev.fields.borrow_mut();
        f.input_type = input_type.to_owned();
        f.data = data.map(str::to_owned);
    }
    if fire(page, key, &ev) {
        InputEventOutcome::Allowed
    } else {
        InputEventOutcome::Canceled
    }
}

pub(crate) fn fire_text_input(page: &Rc<PageDom>, node: NodeId, text: &str) -> bool {
    fire_text_input_outcome(page, node, text) != InputEventOutcome::Canceled
}

fn fire_text_input_outcome(page: &Rc<PageDom>, node: NodeId, text: &str) -> InputEventOutcome {
    let Some(key) = key_of(page, node) else { return InputEventOutcome::Unheard };
    if crate::target::unheard_input(page, "textInput", key, true, None) {
        return InputEventOutcome::Unheard;
    }
    let ev = EventCore::trusted(page, EventInterface::TextEvent, "textInput", true, true);
    {
        let mut f = ev.fields.borrow_mut();
        f.data = Some(text.to_owned());
    }
    if fire(page, key, &ev) {
        InputEventOutcome::Allowed
    } else {
        InputEventOutcome::Canceled
    }
}

fn fire_focus_event(page: &Rc<PageDom>, node: NodeId, ty: &str, bubbles: bool, related: Option<NodeId>) {
    let Some(key) = key_of(page, node) else { return };
    if crate::target::unheard(page, ty) {
        return;
    }
    let ev = EventCore::trusted(page, EventInterface::FocusEvent, ty, bubbles, false);
    ev.fields.borrow_mut().related_target = related.and_then(|r| key_of(page, r));
    fire(page, key, &ev);
}

// ----- focus --------------------------------------------------------------

fn adopt_transition(page: &PageDom, token: &FocusTransition) {
    let previous = page.focus_transition.replace(Some(token.clone()));
    if let Some(previous) = previous {
        if !previous.ptr_eq(token) {
            previous.cancel();
        }
    }
}

fn live_document(page: &PageDom, doc: NodeId, token: &FocusTransition) -> bool {
    token.is_current() && focus_document_is_live(page) && page.document() == doc
}

fn focus_document_is_live(page: &PageDom) -> bool {
    !page.is_disposed() && page.hooks().is_none_or(|h| h.focus_document_is_live())
}

fn live_element(page: &PageDom, doc: NodeId, el: NodeId) -> bool {
    let dom = page.dom.borrow();
    dom.node_document(el).ok() == Some(doc) && dom.is_connected(el).unwrap_or(false)
}

/// [`live_element`] and still being rendered (not in a `display: none` subtree). A text control a
/// `keydown`, `keypress` or `beforeinput` listener hid takes no more of the user input (Chrome:
/// the hidden control is no longer an editor, WPT editing/other
/// edit-in-textcontrol-immediately-after-hidden).
fn live_rendered_element(page: &PageDom, doc: NodeId, el: NodeId) -> bool {
    live_element(page, doc, el) && page.layout().is_visible(&page.dom.borrow(), el)
}

/// The sibling page (an iframe's document sharing this `Dom`) whose document
/// `el` belongs to, when that is not `page`'s own. A node created by one
/// document and adopted into a frame's keeps its wrapper's page, so its
/// `focus()`/`blur()` must be applied by the page that owns it now.
pub(crate) fn sibling_page_of(page: &Rc<PageDom>, el: NodeId) -> Option<Rc<PageDom>> {
    let doc = page.dom.borrow().node_document(el).ok()?;
    sibling_page_of_document(page, doc)
}

/// [`sibling_page_of`] for the document node `doc` itself.
pub(crate) fn sibling_page_of_document(page: &Rc<PageDom>, doc: NodeId) -> Option<Rc<PageDom>> {
    if doc == page.document() {
        return None;
    }
    let realm = page.realms.borrow().values().find_map(|r| r.upgrade())?;
    let scope = realm.scope().ok()?;
    page.sibling_realms(&scope).iter().find_map(|sibling| {
        let s = sibling.scope().ok()?;
        let owner = crate::target::page_of(&s).ok()?;
        (!Rc::ptr_eq(&owner, page) && owner.document() == doc).then_some(owner)
    })
}

/// An element whose focus means the focus of another document (its child
/// browsing context). Focus events across documents carry no relatedTarget,
/// as in Chromium, where the parent never focuses the owner element itself.
fn is_frame_owner(dom: &Dom, el: NodeId) -> bool {
    dom.element(el).is_ok_and(|e| e.is_html() && matches!(&*e.name.local, "iframe" | "frame" | "object" | "embed"))
}

fn request_focus(page: &Rc<PageDom>, target: FocusTarget, prevent_scroll: bool) -> Option<FocusTransition> {
    if !focus_document_is_live(page) {
        return None;
    }
    let doc = page.document();
    let token = FocusTransition::with_prevent_scroll(prevent_scroll);
    adopt_transition(page, &token);
    let hooks = page.hooks();
    let apply = hooks.is_none_or(|h| h.request_focus(target, &token));
    (apply && live_document(page, doc, &token)).then_some(token)
}

/// An open `<dialog>` (via `[open]` or `:popover-open`) is programmatically focusable
/// via `.focus()`, without being a sequential (Tab) focus stop unless it has `tabindex`.
fn is_focusable_dialog(layout: &pyro_dom::layout::Layout, dom: &Dom, el: NodeId) -> bool {
    dom.element(el).is_ok_and(|e| e.is_html() && &*e.name.local == "dialog")
        && dom.is_connected(el).unwrap_or(false)
        && (dom.has_attribute(el, "open").unwrap_or(false) || dom.is_popover_showing(el))
        && layout.is_visible(dom, el)
}

/// Recheck effective inertness after focus listeners have had a chance to change styles.
fn can_focus(page: &PageDom, el: NodeId) -> bool {
    let dom = page.dom.borrow();
    let layout = page.layout();
    (node_focusable(&layout, &dom, el)
        || page.popover.forced_focus(el)
        || is_focusable_dialog(&layout, &dom, el)
        || is_keyboard_focusable_scroller(&layout, &dom, el))
        && !layout.style().is_inert(&dom, el)
}

/// Chrome's keyboard-focusable scroller (`Element::IsScrollableContainerFocusable`, shipped with
/// KeyboardFocusableScrollers): a scroll container that has something to scroll is focusable
/// (`scroller.focus()` works, so the arrow keys, Space and PageUp/PageDown scroll it) even with no
/// `tabindex`, also when it has focusable descendants (Chrome 158 focuses such a scroller with
/// `focus()`; Tab skips it then, see [`is_carousel_tab_stop`]). Pyro takes it for `focus()` only,
/// but for a carousel: a press on it does not focus it, as in Chrome, and Tab navigation does not
/// stop at it. Not the viewport's root or body.
fn is_keyboard_focusable_scroller(layout: &pyro_dom::layout::Layout, dom: &Dom, el: NodeId) -> bool {
    if !dom.element(el).is_ok() || !dom.is_connected(el).unwrap_or(false) || layout.is_root_container(dom, el) {
        return false;
    }
    let axes = layout.style().overflow_axes(dom, el);
    let overflows = (axes.y && layout.scroll_height(dom, el) > layout.client_height(dom, el))
        || (axes.x && layout.scroll_width(dom, el) > layout.client_width(dom, el));
    overflows && layout.is_visible(dom, el)
}

/// A scroll container with a `::scroll-marker-group` (`scroll-marker-group: before | after`, a
/// carousel) is a stop of sequential focus navigation, with or without focusable descendants
/// (Chrome 158 Tab lands on it first, then on its items: WPT shadow-dom focus-navigation
/// reading-flow `carousel-grid-order`). An ordinary scroller with focusable descendants is not.
fn is_carousel_tab_stop(layout: &pyro_dom::layout::Layout, dom: &Dom, el: NodeId) -> bool {
    // The cheap test first: Tab asks this of every element it passes.
    layout.has_scroll_marker_group(dom, el) && is_keyboard_focusable_scroller(layout, dom, el) && !layout.style().is_inert(dom, el)
}

/// Chrome's `KeyboardFocusableScrollers`: a scroll container with something to scroll is a stop
/// of sequential focus navigation when it has no focusable descendants (in its flat tree).
fn is_scroller_tab_stop(layout: &pyro_dom::layout::Layout, dom: &Dom, el: NodeId) -> bool {
    if !is_keyboard_focusable_scroller(layout, dom, el) || layout.style().is_inert(dom, el) {
        return false;
    }
    if layout.has_scroll_marker_group(dom, el) {
        return true;
    }
    !has_focusable_flat_descendant(layout, dom, el)
}

fn has_focusable_flat_descendant(layout: &pyro_dom::layout::Layout, dom: &Dom, root: NodeId) -> bool {
    let mut stack = Vec::new();
    let push_children = |parent: NodeId, stack: &mut Vec<NodeId>| {
        if let Some(sr) = dom.shadow_root(parent).ok().flatten() {
            if let Ok(ch) = dom.children(sr) {
                stack.extend(ch);
            }
            return;
        }
        if dom.element(parent).is_ok_and(|e| e.is_html() && &*e.name.local == "slot") {
            let assigned = dom.assigned_nodes(parent, false).unwrap_or_default();
            if !assigned.is_empty() {
                stack.extend(assigned);
                return;
            }
        }
        if let Ok(ch) = dom.children(parent) {
            stack.extend(ch);
        }
    };
    push_children(root, &mut stack);
    while let Some(node) = stack.pop() {
        if dom.element(node).is_ok() {
            if is_focusable_area(layout, dom, node) || default_summary_stop(layout, dom, node) {
                return true;
            }
            push_children(node, &mut stack);
        }
    }
    false
}

thread_local! {
    /// The `focusVisible` member of the `focus(options)` being run, if given.
    static FOCUS_VISIBLE_OPTION: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// The last mouse press: its page (the `Rc` address) and the flat-tree chain from the pressed
    /// element up. Keyboard scrolling with nothing focused starts at the first node of the chain
    /// still in the document (Chrome's `last_clicked_node_` falls back to a removed node's parent).
    static LAST_PRESS: std::cell::RefCell<Option<(usize, Vec<NodeId>)>> = const { std::cell::RefCell::new(None) };
}

/// Remembers `target`'s flat-tree chain as the last mouse press (see [`LAST_PRESS`]).
fn remember_press(page: &Rc<PageDom>, target: NodeId) {
    let mut chain = Vec::new();
    {
        let dom = page.dom.borrow();
        let mut cur = Some(target);
        while let Some(e) = cur {
            chain.push(e);
            cur = flat_parent_element(&dom, e);
        }
    }
    LAST_PRESS.with(|c| *c.borrow_mut() = Some((Rc::as_ptr(page) as usize, chain)));
}

/// HTML "allow focus steps" for programmatic focus initiated by `caller`:
/// permitted if `focus-without-user-activation` is enabled by permissions policy,
/// `caller` has transient user activation, or `caller`'s navigable currently has focus
/// (itself or a descendant).
pub(crate) fn allow_focus_steps(caller: &PageDom) -> bool {
    crate::permissions_policy::feature_allowed(caller, "focus-without-user-activation")
        || caller.has_transient_activation()
        || caller.hooks().is_none_or(|h| h.window_has_focus())
}

/// `element.focus(options)`: [`focus_element_with_options`] with the `focusVisible` member, which
/// when given decides whether the focused element matches `:focus-visible`.
pub(crate) fn focus_element_from_script(
    page: &Rc<PageDom>,
    el: NodeId,
    prevent_scroll: bool,
    focus_visible: Option<bool>,
) {
    page.failed_script_focus.set(true);
    let entry_caller = pyro_js::entry_realm()
        .and_then(|realm| realm.scope().ok().and_then(|scope| crate::target::page_of(&scope).ok()));
    let caller = entry_caller.as_deref().unwrap_or(page.as_ref());
    if !allow_focus_steps(caller) {
        return;
    }
    let previous = FOCUS_VISIBLE_OPTION.with(|f| f.replace(focus_visible));
    focus_element_with_options(page, el, prevent_scroll);
    FOCUS_VISIBLE_OPTION.with(|f| f.set(previous));
}

/// HTML focusing steps, coordinated with the browsing-context owner.
pub fn focus_element(page: &Rc<PageDom>, el: NodeId) {
    focus_element_with_options(page, el, false);
}

/// HTML focusing steps for a JS `Element` without script `allow_focus_steps` checks (used by
/// Navigation API `potentially reset the focus` when the navigation was user-initiated).
pub fn focus_js_element(s: &pyro_js::Scope<'_>, val: pyro_js::Value<'_>) {
    let Ok(page) = crate::target::page_of(s) else { return };
    if let Some(n) = s.unwrap::<crate::node::Node>(val) {
        focus_element(&page, n.id);
    }
}

/// Focus with the already-converted preventScroll option.
pub fn focus_element_with_options(page: &Rc<PageDom>, el: NodeId, prevent_scroll: bool) {
    if let Some(owner) = sibling_page_of(page, el) {
        return focus_element_with_options(&owner, el, prevent_scroll);
    }
    let doc = page.document();
    if !live_element(page, doc, el) {
        return;
    }
    // A permission element takes focus only with user activation (`permission_element`).
    if crate::permission_element::focus_refused(page, el) {
        return;
    }
    // HTML focusing steps: a `delegatesFocus` host forwards focus to its
    // focus delegate (none when focus is already inside it), and only a
    // focusable area (not inert, being rendered) takes focus.
    let el = {
        let layout = page.layout();
        let dom = page.dom.borrow();
        if dom.is_delegates_focus_host(el) {
            let inside = dom.focused(doc).ok().flatten().is_some_and(|f| dom.shadow_including_contains(el, f));
            match (!inside).then(|| dom.focus_delegate(el, &|n| is_focusable_area(&layout, &dom, n))).flatten() {
                Some(d) => d,
                None => return,
            }
        } else if is_focusable_area(&layout, &dom, el)
            || page.popover.forced_focus(el)
            || is_focusable_dialog(&layout, &dom, el)
            || is_keyboard_focusable_scroller(&layout, &dom, el)
        {
            el
        } else {
            return;
        }
    };
    let prevent_scroll = prevent_scroll || {
        let dom = page.dom.borrow();
        dom.element(el).is_ok_and(|e| e.is_html() && &*e.name.local == "option")
            && dom.option_nearest_select(el).ok().flatten().is_some_and(|s| dom.is_select_picker_open(s))
    };
    if let Some(token) = request_focus(page, FocusTarget::Element(el), prevent_scroll) {
        focus_element_with_transition(page, el, &token);
    }
}

/// Owner application of focus without recursively requesting owner policy.
pub fn focus_element_with_transition(page: &Rc<PageDom>, el: NodeId, token: &FocusTransition) {
    focus_element_transition_inner(page, el, token, true);
}

/// Focuses an ancestor browsing-context container on behalf of a child frame whose own element
/// took focus (a child document inside an inert container can still focus its elements, updating
/// the ancestor's `activeElement` to the frame element).
pub fn focus_owner_with_transition(page: &Rc<PageDom>, el: NodeId, token: &FocusTransition) {
    focus_element_transition_inner(page, el, token, false);
}

fn focus_element_transition_inner(page: &Rc<PageDom>, el: NodeId, token: &FocusTransition, check_focusable: bool) {
    if !token.is_current() || !focus_document_is_live(page) {
        return;
    }
    adopt_transition(page, token);
    let doc = page.document();
    if !live_element(page, doc, el) || (check_focusable && !can_focus(page, el)) {
        return;
    }
    let prev = page.dom.borrow().focused(doc).ok().flatten();
    if prev == Some(el) {
        return;
    }
    // Focus entering or leaving a child document reports no relatedTarget.
    let (blur_related, focus_related) = {
        let dom = page.dom.borrow();
        ((!is_frame_owner(&dom, el)).then_some(el), prev.filter(|&p| !is_frame_owner(&dom, p)))
    };
    if let Some(prev) = prev {
        run_blur(page, doc, prev, blur_related, token);
    }
    if !live_document(page, doc, token) || !live_element(page, doc, el) || (check_focusable && !can_focus(page, el)) {
        return;
    }
    {
        // `:focus-visible` as Chrome decides it: after keyboard input (and
        // for script focus before any pointer press) the focused element
        // shows its ring; after a pointer press only an element that takes
        // typed text does.
        let mut dom = page.dom.borrow_mut();
        // `focus({focusVisible})` decides it when given.
        let visible = FOCUS_VISIBLE_OPTION
            .with(std::cell::Cell::get)
            .unwrap_or_else(|| !page.pointer_modality.get() || takes_typed_text(&dom, el));
        let _ = dom.set_focus_visible(doc, visible);
        let _ = dom.set_focused(doc, Some(el));
        // `focusVisible: false` also keeps a text field from matching.
        if FOCUS_VISIBLE_OPTION.with(std::cell::Cell::get) == Some(false) {
            let _ = dom.set_focus_visible_off(doc, el);
        }
        // The focusgroup's memory follows focus onto its items.
        if let Some((owner, flags)) = dom.focusgroup_owner_of(el) {
            if flags.memory {
                page.focusgroup_memory.borrow_mut().insert(owner, el);
            }
        }
    }
    let text_ctrl = is_text_control(&page.dom.borrow(), el);
    page.text_drag.set(None);
    page.control_drag.set(None);
    if text_ctrl {
        page.editing_target.set(Some(el));
    }
    page.caret_hidden.set(false);
    crate::editing::caret_on_focus(page, el);
    if text_ctrl {
        page.last_selected_control.set(Some(el));
    }
    // If `:focus` styles (e.g. `#host:focus { display: none; }` with `delegatesFocus`) made the
    // newly focused element unrendered, schedule a rendering update so focus fixup blurs it.
    let hidden_after_focus = {
        let dom = page.dom.borrow();
        !page.layout().is_visible(&dom, el)
    };
    if hidden_after_focus {
        if let Some(hooks) = page.hooks() {
            hooks.request_animation_frame();
        }
    }
    page.remember_focus_value(el);
    multifield_on_focus(page, el);
    let scrolled = if token.prevents_scroll() {
        Vec::new()
    } else {
        page.layout.borrow_mut().reveal_for_focus(&page.dom.borrow(), el)
    };
    // A text control's caret is the document selection: Chromium reports
    // the change on focus.
    if is_text_control(&page.dom.borrow(), el) {
        crate::editing::queue_control_selectionchange(page, el);
    }
    page.failed_script_focus.set(false);
    fire_focus_event(page, el, "focus", false, focus_related);
    if !live_document(page, doc, token) || !live_element(page, doc, el) {
        return;
    }
    fire_focus_event(page, el, "focusin", true, focus_related);
    if live_document(page, doc, token) {
        // Interest invokers: focus moved into (or out of) an invoker or its target.
        crate::interest::focus_changed(page, prev, Some(el));
        if live_document(page, doc, token) && live_element(page, doc, el) {
            crate::combobox::on_focus(page, el);
        }
        queue_scroll_targets(page, scrolled);
    }
}

fn queue_scroll_targets(page: &Rc<PageDom>, scrolled: Vec<pyro_dom::layout::ScrollTarget>) {
    for target in scrolled {
        let node = match target {
            pyro_dom::layout::ScrollTarget::Viewport => None,
            pyro_dom::layout::ScrollTarget::Container(node) => Some(node),
        };
        crate::layout_api::fire_scroll(page, node);
    }
}

/// Sets the element being activated (`:active`); restyles only when a sheet
/// depends on `:active` (none does unless the page's own CSS uses it).
fn has_select_ancestor(dom: &pyro_dom::Dom, mut el: Option<NodeId>) -> bool {
    while let Some(c) = el {
        if dom.element(c).is_ok_and(|e| e.is_html() && &*e.name.local == "select") {
            return true;
        }
        el = dom.parent_element(c).ok().flatten();
    }
    false
}

fn set_active(page: &PageDom, doc: NodeId, el: Option<NodeId>) {
    let mut restyle = page.layout.try_borrow().map_or(true, |l| l.style().active_styled());
    let mut dom = page.dom.borrow_mut();
    if !restyle {
        let prev = dom.activated(doc);
        restyle = has_select_ancestor(&dom, prev) || has_select_ancestor(&dom, el);
    }
    let _ = dom.set_activated(doc, el, restyle);
}

fn run_blur(page: &Rc<PageDom>, doc: NodeId, el: NodeId, related: Option<NodeId>, token: &FocusTransition) {
    let _ = page.dom.borrow_mut().set_focused(doc, None);
    {
        let dom = page.dom.borrow();
        let mut layout = page.layout.borrow_mut();
        if layout.is_text_input(&dom, el) {
            layout.element_scroll_to(&dom, el, Some(0), Some(0));
        }
    }
    // A button or checkable input that blurs stops being `:active`, pressed by Space or a pointer
    // (WPT checkable-active-onblur-with-click).
    // The element focus leaves for nothing is the sequential focus navigation starting point.
    if related.is_none() {
        page.sequential_start.set(Some(el));
        page.sequential_start_range.borrow_mut().take();
        page.sequential_start_tabindex.set(None);
        page.sequential_start_column.set(None);
    }
    let held = page.space_target.take().is_some();
    if page.dom.borrow().activated(doc) == Some(el) && (held || space_clickable(&page.dom.borrow(), el)) {
        set_active(page, doc, None);
    }
    if !live_element(page, doc, el) {
        return;
    }
    fire_change_if_dirty(page, el);
    if !live_document(page, doc, token) || !live_element(page, doc, el) {
        return;
    }
    fire_focus_event(page, el, "blur", false, related);
    if !live_document(page, doc, token) || !live_element(page, doc, el) {
        return;
    }
    fire_focus_event(page, el, "focusout", true, related);
}

/// After `owner`'s `disabled` content attribute changed: a connected focused
/// control that it disabled (itself, or a descendant of the fieldset) loses
/// focus at once, as in Chromium: trusted `blur` and `focusout` with no
/// related target, the body active, before the change's MutationObserver
/// callbacks (react-aria synthesizes its own blur otherwise, and a dialog's
/// FocusScope then sees two blurs). A `disabled` write elsewhere moves no
/// focus, nor does one while the focused element is detached.
pub(crate) fn blur_if_focus_disabled(page: &Rc<PageDom>, owner: NodeId, attribute: &str) {
    if attribute.eq_ignore_ascii_case("inert") {
        // HTML focus fixup rule: the focused element in a subtree that became inert is no longer a
        // focusable area and loses focus at the next rendering opportunity (a task of its own here;
        // WPT popovers/popover-focus-inert-invoker).
        let inside = {
            let dom = page.dom.borrow();
            dom.focused(page.document()).ok().flatten().is_some_and(|f| dom.contains(owner, f).unwrap_or(false))
        };
        if inside {
            schedule_focus_fixup(page);
        }
        return;
    }
    if !attribute.eq_ignore_ascii_case("disabled") {
        return;
    }
    let lost = {
        let dom = page.dom.borrow();
        let fieldset = dom.element(owner).is_ok_and(|e| e.is_html() && &*e.name.local == "fieldset");
        dom.focused(page.document()).ok().flatten().filter(|&f| {
            (f == owner || (fieldset && dom.contains(owner, f).unwrap_or(false)))
                && dom.is_connected(f).unwrap_or(false)
                && dom.is_disabled(f).unwrap_or(false)
        })
    };
    if lost.is_some() {
        schedule_rendering_focus_fixup(page);
    }
}

/// Before a script removes `node` (or, with `children_only`, its children):
/// when the focused element is inside what goes, it loses focus first, as in
/// Chromium (`Document::RemoveFocusedElementOfSubtree`): trusted `blur` and
/// `focusout` with no related target while it is still connected, so a
/// root-delegated listener (React's `onBlur`) sees them, and the body is
/// active. A handler that moves the node makes the removal fail as usual.
/// Firefox and the spec's focus fixup rule fire nothing; Chromium-based
/// browsers do (MDN, "Element: blur event").
pub fn blur_before_removal(page: &Rc<PageDom>, node: NodeId, children_only: bool) {
    let (focused, start_range, focused_tabindex) = {
        let mut dom = page.dom.borrow_mut();
        let Some(f) = dom.focused(page.document()).ok().flatten() else { return };
        let in_own_shadow = children_only
            && dom
                .shadow_root(node)
                .ok()
                .flatten()
                .is_some_and(|sr| dom.shadow_including_contains(sr, f));
        let inside = dom.is_connected(node).unwrap_or(false)
            && dom.shadow_including_contains(node, f)
            && !(children_only && (f == node || in_own_shadow));
        if !inside {
            return;
        }
        let focused_tabindex = dom.tab_index(f).ok().filter(|&t| t > 0);
        // HTML "sequential focus navigation starting point": record a live boundary point
        // where the removed subtree sat (or its assigned slot in the flat tree) so Tab and
        // Shift+Tab continue from there even if surrounding nodes are later removed or moved.
        let anchor = if children_only {
            node
        } else {
            dom.assigned_slot_any(node).unwrap_or(node)
        };
        let range = dom.new_live_range(anchor).ok();
        if let Some(r) = &range {
            r.track_shadow_host_removal();
        }
        (f, range, focused_tabindex)
    };
    if crate::editing::editing_host(&page.dom.borrow(), focused).is_some() {
        page.caret_hidden.set(true);
        if page.editing_target.get() == Some(focused) {
            page.editing_target.set(None);
        }
    }
    let doc = page.document();
    let _ = page.dom.borrow_mut().set_focused(doc, None);
    page.focus_values.borrow_mut().remove(&focused);
    crate::interest::focus_changed(page, Some(focused), None);
    // The removal left nothing focused: queue `focusreset` for the document the element was in
    // (whatwg/html#13050).
    let mut dom = page.dom.borrow_mut();
    if let Ok(doc) = dom.node_document(focused) {
        if dom.focused(doc).ok().flatten().is_none() {
            dom.queue_focus_reset(doc);
            if start_range.is_some() {
                page.sequential_start.set(None);
                *page.sequential_start_range.borrow_mut() = start_range;
                page.sequential_start_tabindex.set(focused_tabindex);
                page.sequential_start_column.set(None);
            }
        }
    }
}

/// HTML's focus fixup rule for a focused element that `moveBefore` moved:
/// it keeps focus through the move, and loses it at the next rendering
/// opportunity (here: a task of its own) when it is no longer a focusable
/// area, i.e. it landed in an inert or non-rendered subtree. As in Chromium
/// Schedules the HTML focus fixup rule for the next rendering opportunity
/// ("update the rendering", after rAF and ResizeObserver), falling back to a
/// queued task only when no rendering hooks exist (headless unit tests).
fn schedule_rendering_focus_fixup(page: &Rc<PageDom>) {
    if page.pending_focus_fixup.replace(true) {
        return;
    }
    if let Some(hooks) = page.hooks() {
        hooks.request_rendering_frame();
        return;
    }
    let weak = Rc::downgrade(page);
    page.post_task(Box::new(move || {
        if let Some(page) = weak.upgrade() {
            if page.pending_focus_fixup.get() {
                run_focus_fixup_now(&page);
            }
        }
    }));
}

/// the element then gets `blur` and `focusout` and the body is active.
pub(crate) fn schedule_focus_fixup(page: &Rc<PageDom>) {
    if page.pending_focus_fixup.replace(true) {
        return;
    }
    let weak = Rc::downgrade(page);
    page.post_task(Box::new(move || {
        if let Some(page) = weak.upgrade() {
            if page.pending_focus_fixup.get() {
                run_focus_fixup_now(&page);
            }
        }
    }));
    if let Some(hooks) = page.hooks() {
        hooks.request_rendering_frame();
    }
}

/// Elements that take typed text (text controls, editable content): mouse
/// focus on them still matches `:focus-visible`, as in Chrome.
fn takes_typed_text(dom: &Dom, el: NodeId) -> bool {
    // (A range or color input is no text field: a press on it leaves no `:focus-visible` ring, as in
    // Chrome; WPT css/selectors `focus-visible-003`, `-004`.)
    (is_text_control(dom, el) && !matches!(dom.input_type(el), Ok(InputType::Range | InputType::Color)))
        || crate::editing::editing_host(dom, el).is_some()
}

/// Whether `select` is a listbox (display size above 1) of base appearance (`appearance:
/// base-select`, a customizable select): its options take the focus, the select itself does not.
fn is_base_listbox(layout: &pyro_dom::layout::Layout, dom: &Dom, select: NodeId) -> bool {
    if !dom.element(select).is_ok_and(|e| e.is_html() && &*e.name.local == "select") {
        return false;
    }
    let multiple = dom.has_attribute(select, "multiple").unwrap_or(false);
    let size = dom.get_attribute(select, "size").ok().flatten().and_then(|s| s.trim().parse::<u32>().ok()).filter(|&s| s > 0);
    size.unwrap_or(if multiple { 4 } else { 1 }) > 1 && layout.computed_style_value(dom, select, "appearance") == "base-select"
}

/// The base-appearance listbox select that holds `option` (see [`is_base_listbox`]).
fn option_base_listbox(layout: &pyro_dom::layout::Layout, dom: &Dom, option: NodeId) -> Option<NodeId> {
    if !dom.element(option).is_ok_and(|e| e.is_html() && &*e.name.local == "option") {
        return None;
    }
    let select = dom.option_nearest_select(option).ok().flatten()?;
    is_base_listbox(layout, dom, select).then_some(select)
}

/// [`Dom::is_focusable`] with what depends on style: the options of a base-appearance listbox are
/// focusable areas (an enabled one in an enabled select) and the select itself is not (Chromium's
/// customizable listbox: focus lives on the options).
fn node_focusable(layout: &pyro_dom::layout::Layout, dom: &Dom, el: NodeId) -> bool {
    if in_unrendered_svg_container(dom, el) {
        return false;
    }
    if dom.is_focusable(el).unwrap_or(false) {
        let select = dom.element(el).is_ok_and(|e| e.is_html() && &*e.name.local == "select");
        return !(select && !dom.has_attribute(el, "tabindex").unwrap_or(false) && is_base_listbox(layout, dom, el));
    }
    if dom.is_connected(el).unwrap_or(false)
        && !dom.is_disabled(el).unwrap_or(true)
        && crate::edit_context::has_edit_context(dom, el)
    {
        return true;
    }
    if dom.is_connected(el).unwrap_or(false)
        && !dom.is_disabled(el).unwrap_or(true)
        && dom.has_submit_behavior(el)
        && !dom.is_behavior_disabled(el)
    {
        return true;
    }
    dom.is_connected(el).unwrap_or(false)
        && !dom.is_disabled(el).unwrap_or(true)
        && option_base_listbox(layout, dom, el).is_some_and(|s| !dom.is_disabled(s).unwrap_or(true))
}

/// Whether `el` is an SVG element that is never rendered where it stands: a `<defs>`, `<symbol>`,
/// `<clipPath>`, `<mask>`, `<marker>`, `<pattern>`, gradient or `<filter>`, or inside one (their
/// content only paints through a reference, as a `<use>`'s instance or a paint server). Such an
/// element has no box, so it is no focusable area whatever its `tabindex` (SVG 2 "Focus"; Chrome).
/// One namespace test for every element but an SVG one.
fn in_unrendered_svg_container(dom: &Dom, el: NodeId) -> bool {
    let svg = |n: NodeId| dom.element(n).is_ok_and(|e| e.name.ns == markup5ever::ns!(svg));
    if !svg(el) {
        return false;
    }
    let mut cur = Some(el);
    while let Some(n) = cur {
        if dom.element(n).is_ok_and(|e| {
            e.name.ns == markup5ever::ns!(svg)
                && matches!(
                    &*e.name.local,
                    "defs"
                        | "symbol"
                        | "clipPath"
                        | "mask"
                        | "marker"
                        | "pattern"
                        | "linearGradient"
                        | "radialGradient"
                        | "filter"
                        | "desc"
                        | "metadata"
                        | "script"
                        | "style"
                        | "title"
                )
        }) {
            return true;
        }
        cur = dom.parent_element(n).ok().flatten();
    }
    false
}

/// HTML "focusable area": focusable, not inert, and being rendered (not in
/// a `display: none` subtree nor `visibility: hidden`, as Chrome's
/// focusable-style check). An `<area>` is rendered through its image map.
pub(crate) fn is_focusable_area(layout: &pyro_dom::layout::Layout, dom: &Dom, el: NodeId) -> bool {
    if !node_focusable(layout, dom, el) || layout.style().is_inert(dom, el) {
        return false;
    }
    if dom.element(el).is_ok_and(|e| e.is_html() && &*e.name.local == "area") {
        return pyro_dom::image_map::area_has_image(dom, el);
    }
    let opts = pyro_dom::style::CheckVisibilityOptions { check_visibility: true, check_opacity: false };
    layout.check_visibility(dom, el, opts) && !layout.in_hidden_contents(dom, el)
}

/// A `<details>` with no `<summary>` child, rendered and not inert: Chrome's UA-made default
/// summary is a stop of sequential navigation although the details is no focusable area for
/// `focus()` (its `tabIndex` is -1; [`Dom::is_summaryless_details`]). Tab focuses it with the
/// forced-focus path ([`focus_next`]).
fn default_summary_stop(layout: &pyro_dom::layout::Layout, dom: &Dom, el: NodeId) -> bool {
    dom.is_summaryless_details(el)
        && dom.is_connected(el).unwrap_or(false)
        && !layout.style().is_inert(dom, el)
        && layout.check_visibility(dom, el, pyro_dom::style::CheckVisibilityOptions { check_visibility: true, check_opacity: false })
        && !layout.in_hidden_contents(dom, el)
}

fn unfocusable_focused(page: &Rc<PageDom>) -> Option<NodeId> {
    if page.is_disposed() {
        return None;
    }
    let layout = page.layout();
    let dom = page.dom.borrow();
    let f = dom.focused(page.document()).ok().flatten()?;
    let focusable = ((node_focusable(&layout, &dom, f) || is_keyboard_focusable_scroller(&layout, &dom, f))
        && !layout.style().is_inert(&dom, f)
        && layout.is_visible(&dom, f))
        || default_summary_stop(&layout, &dom, f);
    (!focusable).then_some(f)
}

/// Blurs the focused element when it is not a focusable area any more:
/// disconnected, disabled, inert, or not being rendered.
pub fn run_focus_fixup(page: &Rc<PageDom>) {
    if unfocusable_focused(page).is_some() {
        schedule_focus_fixup(page);
    }
}

/// Synchronously runs the HTML focus fixup rule (used by dialog focusing steps
/// when the dialog is inert so `document.activeElement` updates at once).
pub(crate) fn run_focus_fixup_now(page: &Rc<PageDom>) {
    if let Some(f) = unfocusable_focused(page) {
        page.pending_focus_fixup.set(false);
        blur_element(page, f);
    }
}

/// HTML "update the rendering": when the focused element is no longer being rendered (it or an
/// ancestor became `display: none`), it loses focus, as in Chrome, which blurs it after the style
/// update and fires `blur`/`focusout` (WPT css/selectors `focus-display-none-001`,
/// `focus-within-display-none-001`), or has become inert (WPT inert `dynamic-inert-on-focused-element`).
/// Narrower than [`run_focus_fixup`]: focusability is not rechecked here, so a dialog the dialog focusing steps focused keeps focus, and an `<area>`
/// (rendered through its image map, with no box of its own) is left alone.
pub fn run_rendering_focus_fixup(page: &Rc<PageDom>) {
    if page.is_disposed() {
        return;
    }
    // Permission elements: a change of their look or place restarts their click cooldown (one
    // empty-map test without any).
    crate::permission_element::observe(page);
    if page.pending_focus_fixup.replace(false) {
        run_focus_fixup_now(page);
    }
    if page.dom.borrow().focused(page.document()).ok().flatten().is_none() {
        return;
    }
    let lost = {
        let layout = page.layout();
        let dom = page.dom.borrow();
        let Some(f) = dom.focused(page.document()).ok().flatten() else { return };
        let area = dom.element(f).is_ok_and(|e| e.is_html() && &*e.name.local == "area");
        let dialog = dom.element(f).is_ok_and(|e| e.is_html() && &*e.name.local == "dialog");
        // Not rendered, `visibility: hidden` (Chromium's focusable-style check: a style change or a
        // container query that hides the focused element blurs it; WPT css-conditional
        // `container-queries/layout-dependent-focus`), or inert (`inert` on it or an ancestor, a
        // modal dialog elsewhere): no longer a focusable area.
        let rendered = layout.check_visibility(&dom, f, pyro_dom::style::CheckVisibilityOptions { check_visibility: true, check_opacity: false });
        let focusable = area || dialog
            || node_focusable(&layout, &dom, f)
            || is_keyboard_focusable_scroller(&layout, &dom, f)
            || default_summary_stop(&layout, &dom, f);
        (!area && !page.popover.forced_focus(f) && (!rendered || layout.style().is_inert(&dom, f) || !focusable)).then_some(f)
    };
    if let Some(f) = lost {
        blur_element(page, f);
    }
}

/// Explicit blur keeps the owner's selected frame and remembered edit target.
pub fn blur_element(page: &Rc<PageDom>, el: NodeId) {
    if let Some(owner) = sibling_page_of(page, el) {
        return blur_element(&owner, el);
    }
    if !is_adjusted_focused_element(page, el) {
        return;
    }
    let target = if is_frame_owner(&page.dom.borrow(), el) {
        FocusTarget::Window
    } else {
        FocusTarget::Blur(el)
    };
    if let Some(token) = request_focus(page, target, false) {
        // Owner callbacks may already have changed the active element.
        if is_adjusted_focused_element(page, el) {
            blur_document_with_transition(page, &token);
        }
    }
}

/// Whether `el` is the document's focused element retargeted against `el`'s own tree: the
/// focused element itself, or the shadow host whose shadow tree holds it (an element with
/// `delegatesFocus` is focused through its delegate). HTML "unfocusing steps" run for such a host,
/// as for the element itself (Chrome `Element::blur`: `AdjustedFocusedElementInTreeScope() == this`).
fn is_adjusted_focused_element(page: &PageDom, el: NodeId) -> bool {
    let dom = page.dom.borrow();
    let Some(focused) = dom.focused(page.document()).ok().flatten() else { return false };
    if focused == el {
        return true;
    }
    dom.root_node(el, false).ok().is_some_and(|root| dom.retarget_node(focused, root) == Some(el))
}

/// Runs `f` the way a DOM method called by page script runs: inside a native
/// function (named `name`) called from the page's main world. JavaScriptCore
/// runs microtasks when the outermost call into it returns. Dispatched from
/// Rust, each listener of an event is such a call, with a microtask
/// checkpoint of its own; here the listeners are nested calls, and the
/// microtasks they queue run once, after `f`. Without a live main world `f`
/// runs directly.
fn as_script(page: &Rc<PageDom>, name: &str, f: impl Fn(&Rc<PageDom>) + 'static) {
    let f = Rc::new(f);
    let ran = Rc::new(std::cell::Cell::new(false));
    let call = || -> pyro_js::JsResult<()> {
        let realm = page.main_world_realm().filter(|r| !r.is_disposed()).ok_or(pyro_js::JsError::ContextDestroyed)?;
        let s = realm.scope()?;
        // Weak: the function object lives until it is collected.
        let (weak, f, ran) = (Rc::downgrade(page), f.clone(), ran.clone());
        let native = s.function(name, move |s, _, _| {
            if let Some(page) = weak.upgrade() {
                ran.set(true);
                f(&page);
            }
            Ok(s.undefined())
        })?;
        native.call(None, &[]).map(|_| ())
    };
    let _ = call();
    if !ran.get() {
        f(page);
    }
}

/// A speculation rule set that could not be used (HTML "update speculation rules"): `error`
/// at its `<script>` and, for text that is no rule set (`message`), a `TypeError` reported at the
/// window, after the element's listeners. Both run as one script-like call, so a promise the
/// element's listener resolves continues only once the window has been told too (as in Chrome,
/// where both happen inside the script that inserted the element).
pub fn speculation_rules_error(page: &Rc<PageDom>, el: NodeId, message: Option<String>) {
    as_script(page, "speculationrules", move |page| {
        fire_simple(page, el, "error", false, false);
        let Some(message) = &message else { return };
        let Some(realm) = page.main_world_realm() else { return };
        let Ok(scope) = realm.scope() else { return };
        scope.report_exception(&pyro_js::JsError::Type(message.clone().into()));
    });
}

/// Reports a `<script type="webbundle">` JSON parse (`SyntaxError`) or rule validation
/// (`TypeError`) error at the window without firing `error` on the `<script>` element.
pub fn web_bundle_rule_error(page: &Rc<PageDom>, syntax: bool, message: String) {
    as_script(page, "webbundle", move |page| {
        let Some(realm) = page.main_world_realm() else { return };
        let Ok(scope) = realm.scope() else { return };
        let err = if syntax {
            pyro_js::JsError::Syntax(message.clone().into())
        } else {
            pyro_js::JsError::Type(message.clone().into())
        };
        scope.report_exception(&err);
    });
}

/// Fires `load` or `error` on a `<script type="webbundle">` element.
pub fn web_bundle_event(page: &Rc<PageDom>, el: NodeId, name: &'static str) {
    as_script(page, "webbundle", move |page| {
        fire_simple(page, el, name, false, false);
    });
}

/// [`focus_element`] as a script's `el.focus()` runs it (see [`as_script`]):
/// what a client's bare focus is. A user's focus comes with a pointer or key
/// event, dispatched by the browser, whose listeners each get a microtask
/// checkpoint. A focus without one exists only in script (Playwright's
/// `focus`, and the focus its `fill`, `press` and `type` start with, call
/// `focus()` from an injected script), where the listeners of `focus` and
/// `focusin` run back to back. A page that renders in a microtask and
/// replaces the focused control (React) would otherwise do so between two
/// listeners of one `focusin`, whose later listeners then see a detached
/// target (react-aria's focus scope takes that for focus leaving the scope).
pub fn script_focus(page: &Rc<PageDom>, el: NodeId) {
    as_script(page, "focus", move |page| focus_element(page, el));
}

/// Reveals `el` and flushes any resulting `scroll` events before running
/// [`script_focus`], so a focus-triggered overlay with a close-on-scroll
/// listener (e.g. React-Aria `Tooltip`) does not receive the focus-reveal's
/// own async `scroll` event right after mounting.
pub fn driver_focus(page: &Rc<PageDom>, el: NodeId) {
    let doc = page.document();
    let should_reveal = {
        let dom = page.dom.borrow();
        dom.focused(doc).ok().flatten() != Some(el)
    } && can_focus(page, el);
    if should_reveal {
        let scrolled = page.layout.borrow_mut().reveal_for_focus(&page.dom.borrow(), el);
        if !scrolled.is_empty() {
            queue_scroll_targets(page, scrolled);
            crate::layout_api::flush_pending_scrolls(page);
        }
    }
    if page.failed_script_focus.replace(false) && should_reveal {
        let target = {
            let dom = page.dom.borrow();
            dom.parent_element(el).ok().flatten().or_else(|| dom.document_element(doc).ok().flatten())
        };
        if let Some(target) = target {
            as_script(page, "focus", move |page| {
                fire_focus_event(page, target, "focus", false, None);
            });
        }
    }
    script_focus(page, el);
}

/// [`blur_element`] as a script's `el.blur()` runs it (see [`script_focus`]).
pub fn script_blur(page: &Rc<PageDom>, el: NodeId) {
    as_script(page, "blur", move |page| blur_element(page, el));
}

/// Script `window.focus()` gated by HTML "allow focus steps".
pub fn focus_window_from_script(page: &Rc<PageDom>, fallback_caller: Option<&PageDom>) {
    let entry_caller = pyro_js::entry_realm()
        .and_then(|realm| realm.scope().ok().and_then(|scope| crate::target::page_of(&scope).ok()));
    let caller = entry_caller.as_deref().or(fallback_caller).unwrap_or(page.as_ref());
    if !allow_focus_steps(caller) {
        return;
    }
    focus_window(page);
}

pub fn focus_window(page: &Rc<PageDom>) {
    if let Some(token) = request_focus(page, FocusTarget::Window, false) {
        // A script's `window.focus()` leaves the document's own focused element alone (Chrome: the
        // frame becomes the focused one, `document.activeElement` stays); only one that is a frame
        // owner, because the focus was in that child frame and has now come back, is cleared (WPT
        // focus/activeelement-after-calling-window-focus).
        let in_child_frame = {
            let dom = page.dom.borrow();
            dom.focused(page.document()).ok().flatten().is_some_and(|el| is_frame_owner(&dom, el))
        };
        if in_child_frame {
            focus_window_with_transition(page, &token);
        }
    }
}

/// Window activation clears local activeElement, retaining editing selection.
pub fn focus_window_with_transition(page: &Rc<PageDom>, token: &FocusTransition) {
    blur_document_with_transition(page, token);
}

/// Fires element and window `blur`/`focus` events when a top-level browsing context loses or
/// regains OS/window focus without clearing `document.activeElement` (HTML "focus update steps").
pub fn fire_window_focus_transition(page: &Rc<PageDom>, focused: bool) {
    if page.is_disposed() || page.is_detached() {
        return;
    }
    let el = page.dom.borrow().focused(page.document()).ok().flatten();
    if focused {
        crate::lifecycle::window_focus(page, true);
        if let Some(el) = el {
            if page.dom.borrow().is_connected(el).unwrap_or(false) {
                fire_focus_event(page, el, "focus", false, None);
                fire_focus_event(page, el, "focusin", true, None);
            }
        }
    } else {
        if let Some(el) = el {
            if page.dom.borrow().is_connected(el).unwrap_or(false) {
                fire_focus_event(page, el, "blur", false, None);
                fire_focus_event(page, el, "focusout", true, None);
            }
        }
        crate::lifecycle::window_focus(page, false);
    }
}

/// Owner blur of an old document, without recursively invoking the owner hook.
pub fn blur_document_with_transition(page: &Rc<PageDom>, token: &FocusTransition) {
    if !token.is_current() || !focus_document_is_live(page) {
        return;
    }
    adopt_transition(page, token);
    let doc = page.document();
    let prev = page.dom.borrow().focused(doc).ok().flatten();
    if let Some(prev) = prev {
        if crate::editing::editing_host(&page.dom.borrow(), prev).is_some() {
            page.caret_hidden.set(true);
        }
        run_blur(page, doc, prev, None, token);
        if live_document(page, doc, token) {
            crate::interest::focus_changed(page, Some(prev), None);
        }
    }
}

/// Non-event teardown. Never resurrects selection after detach/navigation.
pub fn clear_document_focus(page: &PageDom) {
    if let Some(token) = page.focus_transition.take() {
        token.cancel();
    }
    let _ = page.dom.borrow_mut().clear_focused_on_teardown(page.document());
    page.focus_values.borrow_mut().clear();
    page.editing_target.set(None);
    page.space_target.set(None);
}

/// A remembered text control is distinct from document.activeElement.
/// The returned node must still belong to this connected document.
pub fn remembered_editing_target(page: &PageDom) -> Option<NodeId> {
    page.editing_target.get().filter(|&el| focus_document_is_live(page) && live_element(page, page.document(), el))
}

fn accepts_keyboard(page: &PageDom) -> bool {
    focus_document_is_live(page) && page.hooks().is_none_or(|h| h.is_focused())
}

/// Text controls fire `change` on commit when their value differs from the
/// value at focus time.
fn fire_change_if_dirty(page: &Rc<PageDom>, el: NodeId) {
    // Leaving a control the user edited commits the edit: it gets user
    // validity (`:user-valid` / `:user-invalid`) even when the value ends up
    // as it was at focus time.
    let edited = page.dom.borrow().control_state(el).ok().flatten().is_some_and(|c| c.user_edited);
    if edited {
        let _ = page.dom.borrow_mut().set_user_validity(el, true);
    }
    // As Chrome: a value only script changed since focus fires no change.
    let since_focus = page.dom.borrow().control_state(el).ok().flatten().is_some_and(|c| c.edited_since_focus);
    let current = page.dom.borrow().value(el).ok();
    if let (Some(cur), Some(old)) = (current, page.take_focus_value(el)) {
        if since_focus && cur != old && is_text_control(&page.dom.borrow(), el) {
            fire_user_change(page, el);
        }
    }
}

/// `change` for a value the user committed: the control gets user validity
/// first (HTML §4.10.18.6), so `change` listeners and `:user-invalid` agree.
pub fn fire_user_change(page: &Rc<PageDom>, el: NodeId) {
    let _ = page.dom.borrow_mut().set_user_validity(el, true);
    fire_simple(page, el, "change", true, false);
}

fn is_text_control(dom: &Dom, el: NodeId) -> bool {
    match dom.element(el) {
        Ok(e) if e.is_html() && &*e.name.local == "textarea" => true,
        Ok(e) if e.is_html() && &*e.name.local == "input" => !matches!(
            dom.input_type(el),
            Ok(InputType::Checkbox
                | InputType::Radio
                | InputType::File
                | InputType::Submit
                | InputType::Reset
                | InputType::Button
                | InputType::Image
                | InputType::Hidden)
        ),
        _ => false,
    }
}

// ----- click activation ------------------------------------------------------

/// What an activation target's legacy-pre-activation behavior changed, for
/// its legacy-canceled-activation behavior to undo.
#[derive(Debug)]
enum LegacyPreActivation {
    None,
    Checkbox { checked: bool, indeterminate: bool },
    Radio { was_checked: bool, previously_checked: Vec<NodeId> },
}

/// The one activation target of a click (DOM "dispatch" steps 6.5 and 6.9).
#[derive(Debug)]
struct ActivationTarget {
    el: NodeId,
    legacy: LegacyPreActivation,
    /// The elements of the event's path after `el` that the activation could have reached (a
    /// label without a labeled control passes the click on to the first with activation
    /// behavior).
    rest: Vec<NodeId>,
}

fn local(dom: &Dom, id: NodeId) -> Option<String> {
    dom.element(id).ok().filter(|e| e.is_html()).map(|e| e.name.local.to_string())
}

/// The `href` of an SVG `a` element (`href`, else `xlink:href`): a hyperlink
/// as an HTML `a` is (SVG 2 "Links out of SVG content"); or of a MathML `a`
/// with an `href`, which is one too (HTML "Links" lists it among the elements
/// that create hyperlinks, MathML Core "Attributes common to HTML and MathML
/// elements": a click follows it by the same activation behavior; no `xlink`).
fn svg_link_href(dom: &Dom, el: NodeId) -> Option<&str> {
    let e = dom.element(el).ok()?;
    if &*e.name.local != "a" {
        return None;
    }
    if e.name.ns == markup5ever::ns!(mathml) {
        return dom.get_attribute(el, "href").ok().flatten();
    }
    if e.name.ns != markup5ever::ns!(svg) {
        return None;
    }
    dom.get_attribute(el, "href")
        .ok()
        .flatten()
        .or_else(|| dom.get_attribute_ns(el, Some("http://www.w3.org/1999/xlink"), "href").ok().flatten())
}

/// HTML elements that have activation behavior: every `input` but a hidden
/// one (as Chrome: a click on it inside a label activates the label) and
/// every `button` (whatever their state: a disabled control is still the
/// activation target and merely does nothing), `label`, and, as in
/// browsers, `a`/`area` with an `href` and a `details`' own `summary`.
fn has_activation_behavior(dom: &Dom, el: NodeId) -> bool {
    match local(dom, el).as_deref() {
        Some("input") => dom.input_type(el).ok() != Some(InputType::Hidden),
        // A label is the activation target whether or not it has a labeled control: which it
        // has is decided when its activation behavior runs, after the click's listeners, and
        // without one the click activates what is around it, such as a button or link it is in
        // (`run_activation_behavior`).
        Some("button" | "label" | "menuitem" | "menuitemcheckbox" | "menuitemradio") => true,
        // A permission element asks for its capability when the user clicks it.
        Some("geolocation" | "install" | "usermedia" | "camera" | "microphone") => true,
        Some("a" | "area") => dom.has_attribute(el, "href").unwrap_or(false),
        Some("summary") => dom.is_details_summary(el),
        _ => svg_link_href(dom, el).is_some() || (dom.has_submit_behavior(el) && dom.is_form_associated(el)),
    }
}

/// An `a` or `area` (HTML), or an SVG or MathML `a`: whatever its `href` is.
fn is_link_element(dom: &Dom, el: NodeId) -> bool {
    match local(dom, el).as_deref() {
        Some("a" | "area") => true,
        Some(_) => false,
        None => dom.element(el).is_ok_and(|e| &*e.name.local == "a"),
    }
}

/// A link a click follows now: an `a`/`area` with an `href`, or an SVG or MathML link.
fn is_live_link(dom: &Dom, el: NodeId) -> bool {
    match local(dom, el).as_deref() {
        Some("a" | "area") => dom.has_attribute(el, "href").unwrap_or(false),
        Some(_) => false,
        None => svg_link_href(dom, el).is_some(),
    }
}

/// The first of `nodes` (an event path, innermost first) that is a live link.
fn first_live_link(page: &Rc<PageDom>, nodes: &[NodeId]) -> Option<NodeId> {
    let dom = page.dom.borrow();
    let link = nodes.iter().copied().find(|&n| is_live_link(&dom, n));
    link
}

/// The link a control that did not handle its click lets be followed: the first live link of
/// `nodes` (the event path after that control), unless an element with activation behavior of its
/// own is in between. That one is the activation target of the click's path from there up (DOM
/// "dispatch": one activation target, the nearest), so the link beyond it is not followed: a
/// `<label>` around a `<button type=button>` in a link (WPT dom/events
/// Event-dispatch-single-activation-behavior). Only the control itself, being plain, steps aside
/// for the link around it (Chrome follows `<a><button type=button>`).
fn first_live_link_beyond_control(page: &Rc<PageDom>, nodes: &[NodeId]) -> Option<NodeId> {
    let dom = page.dom.borrow();
    for &n in nodes {
        if is_live_link(&dom, n) {
            return Some(n);
        }
        if has_activation_behavior(&dom, n) {
            return None;
        }
    }
    None
}

/// A followed link's activation behavior; an editable link does not navigate (as Chrome's
/// `IsLiveLink`).
fn follow_link(page: &Rc<PageDom>, link: NodeId) {
    if !crate::editing::is_editable(&page.dom.borrow(), link) {
        follow_hyperlink(page, link);
    }
}

/// An HTML submit button, enabled or not: `input` in the Submit or Image
/// state, or a `button` that is neither a reset nor a plain button.
fn is_submit_button(dom: &Dom, el: NodeId) -> bool {
    match local(dom, el).as_deref() {
        Some("input") => matches!(dom.input_type(el), Ok(InputType::Submit | InputType::Image)),
        Some("button") => crate::popover::button_is_submit(dom, el),
        _ => dom.has_submit_behavior(el) && dom.is_form_associated(el),
    }
}

/// HTML interactive content that has no activation behavior of its own: a
/// click inside it does not activate a `label` around it.
fn swallows_label_click(dom: &Dom, el: NodeId) -> bool {
    match local(dom, el).as_deref() {
        // A nested label too: one without a labeled control passes the click on to the outer
        // label, which must not forward it.
        Some("select" | "textarea" | "details" | "iframe" | "embed" | "label") => true,
        Some("audio" | "video") => dom.has_attribute(el, "controls").unwrap_or(false),
        Some("img") => dom.has_attribute(el, "usemap").unwrap_or(false),
        _ => false,
    }
}

/// HTML legacy-pre-activation behavior (`input` checkboxes and radio
/// buttons): the control is already toggled when the click's listeners run.
fn legacy_pre_activation(page: &Rc<PageDom>, el: NodeId) -> LegacyPreActivation {
    let mut dom = page.dom.borrow_mut();
    if local(&dom, el).as_deref() != Some("input") {
        return LegacyPreActivation::None;
    }
    match dom.input_type(el) {
        Ok(InputType::Checkbox) => {
            let checked = dom.checked(el).unwrap_or(false);
            let indeterminate = dom.control_state(el).ok().flatten().is_some_and(|c| c.indeterminate);
            let _ = dom.set_checked(el, !checked);
            if indeterminate {
                if let Ok(state) = dom.control_state_mut(el) {
                    state.indeterminate = false;
                }
            }
            LegacyPreActivation::Checkbox { checked, indeterminate }
        }
        Ok(InputType::Radio) => {
            let was_checked = dom.checked(el).unwrap_or(false);
            let previously_checked = radio_group_checked(&dom, el);
            let _ = dom.set_checked(el, true);
            LegacyPreActivation::Radio { was_checked, previously_checked }
        }
        _ => LegacyPreActivation::None,
    }
}

/// HTML legacy-canceled-activation behavior: the canceled click leaves the
/// checkbox or radio group as it was.
fn legacy_canceled_activation(page: &Rc<PageDom>, el: NodeId, legacy: LegacyPreActivation) {
    let mut dom = page.dom.borrow_mut();
    match legacy {
        LegacyPreActivation::Checkbox { checked, indeterminate } => {
            let _ = dom.set_checked(el, checked);
            // Both as they were, whatever the listeners set meanwhile.
            if let Ok(state) = dom.control_state_mut(el) {
                state.indeterminate = indeterminate;
            }
        }
        LegacyPreActivation::Radio { was_checked, previously_checked } => {
            let _ = dom.set_checked(el, was_checked);
            for p in previously_checked {
                let _ = dom.set_checked(p, true);
            }
        }
        LegacyPreActivation::None => {}
    }
}

/// Dispatches a click-like event with activation behavior (HTML "activation
/// behavior" + legacy pre-activation for checkboxes/radios). Used for both
/// trusted input and `dispatchEvent`/`click()`.
pub fn dispatch_with_activation(page: &Rc<PageDom>, target: NodeId, ev: &EventData) -> bool {
    dispatch_click(page, target, ev, false)
}

/// [`dispatch_with_activation`], without any activation behavior when `handled` (pyro: a click on
/// an enabled `::scroll-button()` is handled by the button, so a link it is in is not followed:
/// WPT css-overflow `scroll-button-link-activation`).
fn dispatch_click(page: &Rc<PageDom>, target: NodeId, ev: &EventData, handled: bool) -> bool {
    let is_click = &*ev.state.borrow().ty == "click"
        && matches!(ev.iface, EventInterface::MouseEvent | EventInterface::PointerEvent);
    let Some(key) = key_of(page, target) else { return true };
    if !is_click {
        // (A dblclick at a child of a disabled control stops below it as a click does; an
        // auxclick is dispatched all the way: Chromium sends it to a disabled control and its
        // ancestors, WPT disabled-elements/disabled-event-dispatch-additional.)
        let stop = if ev.state.borrow().is_trusted && &*ev.state.borrow().ty != "auxclick" {
            disabled_control_of(page, target).and_then(|control| key_of(page, control))
        } else {
            None
        };
        return crate::target::fire_with(page, key, stop, ev, &mut |_| {});
    }
    let (bubbles, trusted) = {
        let state = ev.state.borrow();
        (state.bubbles, state.is_trusted)
    };
    // DOM "dispatch": the activation target is the target, else the first
    // item of the event's path with activation behavior; the path follows
    // slots and shadow hosts, and an item that is not a target of the event
    // only counts when the event bubbles. Its legacy-pre-activation behavior
    // runs before the first listener.
    let mut activation: Option<ActivationTarget> = None;
    // The event path's elements as dispatched (a click's default actions walk it again after
    // the listeners ran, for a link the click listeners gave an `href`).
    let mut chain: Vec<NodeId> = Vec::new();
    // A trusted click on a child of a disabled form control stops below the control.
    let stop = if trusted { disabled_control_of(page, target).and_then(|control| key_of(page, control)) } else { None };
    let not_canceled = crate::target::fire_with(page, key, stop, ev, &mut |path| {
        if handled {
            return;
        }
        let (pos, nodes) = {
            let dom = page.dom.borrow();
            let nodes: Vec<NodeId> = path
                .iter()
                .filter(|item| bubbles || item.at_target())
                .filter_map(|item| dom.key_node(item.invocation_target))
                .collect();
            let pos = nodes.iter().position(|&el| {
                // A user's click is not dispatched at a disabled form control
                // (HTML): it does not activate one it reaches either.
                let skipped = trusted && dom.is_disabled(el).unwrap_or(false);
                !skipped && has_activation_behavior(&dom, el)
            });
            (pos, nodes)
        };
        activation = pos.map(|i| ActivationTarget {
            el: nodes[i],
            legacy: legacy_pre_activation(page, nodes[i]),
            rest: nodes[i + 1..].to_vec(),
        });
        chain = nodes;
    });
    let (el, legacy, rest) = match activation {
        Some(ActivationTarget { el, legacy, rest }) => (Some(el), legacy, rest),
        None => (None, LegacyPreActivation::None, Vec::new()),
    };
    if !not_canceled {
        if let Some(el) = el {
            legacy_canceled_activation(page, el, legacy);
        }
        return false;
    }
    // Chromium's default event handlers run after the listeners, on what the path is then: a
    // link the listeners gave an `href` is followed though it had none when the click was
    // dispatched (WPT the-button-element controls-inside-link-activation), and one that lost it
    // is not. A control that handles the click (a form's submit or reset button, a checkbox)
    // stops it there; every other one lets a link around it be followed.
    // A pointer click on a details with no `<summary>`, in the first line (Chrome's UA default
    // summary): it toggles `open` (WPT details-toggle-source "click details"). A keyboard or script
    // click (pointer id -1) does not (`keyboard_click` does it for keys).
    if trusted && el.is_none() && target_is_default_summary_hit(page, target, ev) {
        let _ = page.dom.borrow_mut().toggle_attribute(target, "open", None);
    }
    let el_is_link = el.is_some_and(|el| is_link_element(&page.dom.borrow(), el));
    // Where a link is looked for: the whole path when a link (or nothing) was the activation
    // target, else what is after the control that did not handle the click.
    let link_from_start = el.is_none() || el_is_link;
    let start_link = if link_from_start { first_live_link(page, &chain) } else { None };
    if el.is_none() && start_link.is_none() {
        return true;
    }
    // The navigation the activation behavior starts is user-initiated (`NavigateEvent.userInitiated`)
    // when the click is the user's (trusted), not script's (`a.click()`).
    let outer = TRUSTED_ACTIVATION.with(|flag| flag.replace(trusted));
    // Soft Navigations: what a followed link or a submitted form starts descends from the click.
    let interaction = if trusted && crate::perf::softnav::ENABLED { crate::perf::softnav::activation_begin(page, ev) } else { None };
    match el {
        Some(el) if !link_from_start => {
            if !run_activation_behavior(page, el, legacy, target, ev, &rest) {
                if let Some(link) = first_live_link_beyond_control(page, &rest) {
                    follow_link(page, link);
                }
            }
        }
        // A link is the activation target (or none was when the click was dispatched): the first
        // link that is one now, from the click's target up.
        _ => {
            if let Some(link) = start_link {
                follow_link(page, link);
            }
        }
    }
    if let Some(token) = interaction {
        crate::perf::softnav::activation_end(page, token);
    }
    TRUSTED_ACTIVATION.with(|flag| flag.set(outer));
    true
}

/// Whether the click `ev` hit the UA default summary of the `<details>` `target` has no summary
/// child: the first line of its box (pyro does not lay the summary row out; the box of a closed
/// details is that line, an open one's starts with it).
fn target_is_default_summary_hit(page: &Rc<PageDom>, target: NodeId, ev: &EventData) -> bool {
    if !page.dom.borrow().is_summaryless_details(target) {
        return false;
    }
    let (y, positionless) = {
        let f = ev.fields.borrow();
        (f.client_y, f.pointer_id == -1)
    };
    if positionless || !matches!(ev.iface, EventInterface::MouseEvent | EventInterface::PointerEvent) {
        return false;
    }
    let layout = page.layout();
    let dom = page.dom.borrow();
    let rect = layout.bounding_client_rect(&dom, target).layout_units();
    let px = |name: &str| layout.computed_style_value(&dom, target, name).trim_end_matches("px").parse::<f64>().ok();
    let line = px("line-height").or_else(|| px("font-size").map(|f| f * 1.2)).unwrap_or(18.0);
    y >= rect.top() && y < rect.top() + line.max(1.0)
}

thread_local! {
    /// Whether the activation behavior now running is that of a trusted click.
    static TRUSTED_ACTIVATION: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether a navigation requested now comes from a trusted click's activation behavior (a
/// followed link, a submitted form): HTML "user involvement" is "activation".
pub(crate) fn user_initiated_navigation() -> bool {
    TRUSTED_ACTIVATION.with(std::cell::Cell::get)
}

/// HTML activation behavior of `el`, the activation target of the click
/// `ev` dispatched at `target`. Whether it handled the click: false for a control that did
/// nothing a link around it would not also do (a plain button, a `popovertarget` or command
/// button, a text field, a submit button without a form: Chromium follows the link then, WPT
/// the-button-element controls-inside-link-activation), true for the rest.
fn run_activation_behavior(
    page: &Rc<PageDom>,
    el: NodeId,
    legacy: LegacyPreActivation,
    target: NodeId,
    ev: &EventData,
    rest: &[NodeId],
) -> bool {
    let Some(name) = local(&page.dom.borrow(), el) else {
        if svg_link_href(&page.dom.borrow(), el).is_some() {
            follow_hyperlink(page, el);
        }
        return true;
    };
    match name.as_str() {
        "input" => {
            let (ty, disabled, connected) = {
                let dom = page.dom.borrow();
                let Ok(ty) = dom.input_type(el) else { return true };
                (ty, dom.is_disabled(el).unwrap_or(false), dom.is_connected(el).unwrap_or(false))
            };
            let mut handled = true;
            match ty {
                // A checkbox or radio button need not be mutable; a detached
                // one fires nothing.
                InputType::Checkbox | InputType::Radio => {
                    // Clicking the radio button that is already checked changes nothing.
                    let unchanged = matches!(legacy, LegacyPreActivation::Radio { was_checked: true, .. });
                    if connected && !unchanged {
                        fire_input_event(page, el, "input", "", None, false);
                        fire_user_change(page, el);
                    }
                }
                _ if disabled => {}
                InputType::Submit | InputType::Image => {
                    let form = page.dom.borrow().form_owner(el).ok().flatten();
                    if let Some(f) = form {
                        match image_button_coordinate(page, el, ev) {
                            Some((xy, exact)) => crate::formdata::with_selected_coordinate(page, el, xy, exact, || {
                                submit_form(page, f, Some(el), true)
                            }),
                            None => submit_form(page, f, Some(el), true),
                        }
                    } else {
                        handled = false;
                    }
                }
                InputType::Reset => {
                    let form = page.dom.borrow().form_owner(el).ok().flatten();
                    if let Some(f) = form {
                        reset_form_by_activation(page, f);
                    } else {
                        handled = false;
                    }
                }
                InputType::File => {
                    page.consume_transient_activation();
                    if let Some(h) = page.hooks() {
                        let multiple = page.dom.borrow().has_attribute(el, "multiple").unwrap_or(false);
                        h.file_chooser(el, multiple);
                    }
                }
                InputType::Color
                | InputType::Date
                | InputType::DateTimeLocal
                | InputType::Month
                | InputType::Time
                | InputType::Week => {
                    page.consume_transient_activation();
                    if ev.state.borrow().is_trusted {
                        crate::popover::show_input_picker(page, el);
                    }
                }
                // A button or a text field: nothing a link around it would not also do, except a
                // text-like field with a `list` `<datalist>` opens its picker on trusted click.
                _ => {
                    if ev.state.borrow().is_trusted
                        && crate::show_picker::input_has_picker(&page.dom.borrow(), el)
                    {
                        page.consume_transient_activation();
                        crate::popover::show_input_picker(page, el);
                    } else {
                        handled = false;
                    }
                }
            }
            if !disabled && matches!(ty, InputType::Submit | InputType::Image | InputType::Reset | InputType::Button) {
                crate::popover::popover_target_activation(
                    page,
                    el,
                    target,
                    ev.state.borrow().is_trusted,
                    ev.fields.borrow().pointer_id == -1,
                );
            }
            handled
        }
        "button" => {
            let (disabled, form, ty) = {
                let dom = page.dom.borrow();
                (
                    dom.is_disabled(el).unwrap_or(false),
                    dom.form_owner(el).ok().flatten(),
                    dom.get_attribute(el, "type").ok().flatten().map(|t| t.to_ascii_lowercase()),
                )
            };
            if disabled {
                return true;
            }
            // With a form owner, a submit or reset button does only that and
            // the Auto state (no valid `type`) does nothing; only
            // `type=button` goes on to its command.
            if let Some(f) = form {
                match ty.as_deref() {
                    Some("reset") => {
                        reset_form_by_activation(page, f);
                        return true;
                    }
                    Some("button") => {}
                    _ if crate::popover::button_is_submit(&page.dom.borrow(), el) => {
                        submit_form(page, f, Some(el), true);
                        return true;
                    }
                    _ => return true,
                }
            }
            // `commandfor`, else `popovertarget`; a link around the button is followed too.
            let trusted = ev.state.borrow().is_trusted;
            let from_keyboard = ev.fields.borrow().pointer_id == -1;
            crate::popover::button_activation(page, el, target, trusted, from_keyboard);
            false
        }
        "menuitem" => {
            if page.dom.borrow().is_disabled(el).unwrap_or(false) {
                return true;
            }
            let trusted = ev.state.borrow().is_trusted;
            let from_keyboard = ev.fields.borrow().pointer_id == -1;
            let submenu_menulist = {
                let dom = page.dom.borrow();
                dom.parent(el)
                    .ok()
                    .flatten()
                    .filter(|&p| local(&dom, p).as_deref() == Some("submenu"))
                    .and_then(|submenu| {
                        dom.children(submenu).ok().and_then(|mut ch| {
                            ch.find(|&c| local(&dom, c).as_deref() == Some("menulist"))
                        })
                    })
            };
            if let Some(menulist) = submenu_menulist {
                let (showing, focused_on_invoker) = {
                    let dom = page.dom.borrow();
                    (
                        dom.is_popover_showing(menulist),
                        dom.focused(page.document()).ok().flatten() == Some(el),
                    )
                };
                if showing && from_keyboard && trusted && focused_on_invoker {
                    crate::popover::focus_menulist_edge_item(page, menulist, trusted, true, false);
                } else if showing {
                    if take_menu_opened_on_down(el) {
                        // Opened on mousedown of this same press; keep open on mouseup click.
                    } else {
                        let _ = crate::popover::hide_popover(page, menulist, true, true, false, Some(el));
                    }
                } else if crate::popover::check_popover_validity(page, menulist, false, false).unwrap_or(false) {
                    let _ = crate::popover::show_popover(page, menulist, false, Some(el));
                    crate::popover::focus_menulist_edge_item(page, menulist, trusted, from_keyboard, false);
                }
                true
            } else if page.dom.borrow().has_attribute(el, "commandfor").unwrap_or(false) {
                let target_is_menulist = {
                    let dom = page.dom.borrow();
                    dom.invoker_target(el, pyro_dom::dom::InvokerTarget::CommandFor)
                        .ok()
                        .flatten()
                        .and_then(|t| dom.resolve_reference_target(t).ok().flatten())
                        .is_some_and(|t| local(&dom, t).as_deref() == Some("menulist"))
                };
                if !target_is_menulist {
                    crate::popover::dismiss_ancestor_menulists(page, el);
                }
                crate::popover::button_activation(page, el, target, trusted, from_keyboard);
                true
            } else {
                crate::popover::dismiss_ancestor_menulists(page, el);
                true
            }
        }
        "menuitemcheckbox" | "menuitemradio" => {
            let (disabled, was_checked) = {
                let dom = page.dom.borrow();
                (dom.is_disabled(el).unwrap_or(false), dom.checked(el).unwrap_or(false))
            };
            if disabled {
                return true;
            }
            let next_checked = !was_checked;
            let _ = page.dom.borrow_mut().set_checked(el, next_checked);
            queue_simple(page, el, "checked", false, false);
            crate::popover::dismiss_ancestor_menulists(page, el);
            true
        }
        "geolocation" | "install" | "usermedia" | "camera" | "microphone" => {
            crate::permission_element::activate(page, el, ev, target);
            // It handles the click (a permission request), whatever surrounds it.
            true
        }
        // As Chrome's `IsLiveLink`: an editable link does not navigate.
        "a" | "area" if crate::editing::is_editable(&page.dom.borrow(), el) => true,
        "a" | "area" => {
            follow_hyperlink(page, el);
            true
        }
        "label" => {
            let control = crate::html::labeled_control(&page.dom.borrow(), el);
            if let Some(c) = control {
                // A click on the control itself, or inside interactive
                // content of the label, is not forwarded.
                let forwarded = {
                    let dom = page.dom.borrow();
                    let mut inside = false;
                    let mut cur = Some(target);
                    while let Some(n) = cur.filter(|&n| n != el) {
                        inside |= n == c || swallows_label_click(&dom, n);
                        cur = dom.parent(n).ok().flatten();
                    }
                    !inside
                };
                if forwarded {
                    let not_canceled = forward_click(page, c, ev);
                    let trusted = ev.state.borrow().is_trusted;
                    // Chrome focuses the labeled control with the mouse focus type: no
                    // `:focus-visible` on a checkbox (WPT css/selectors `focus-visible-026`).
                    page.pointer_modality.set(true);
                    focus_element(page, c);
                    if not_canceled && trusted && crate::popover::is_dropdown_select(page, c) {
                        crate::popover::show_select_picker(page, c);
                    }
                }
                true
            } else {
                // No labeled control (now, after the listeners: one may have been given or taken
                // during the click): as Chromium, the click activates the nearest ancestor with
                // activation behavior instead (WPT the-button-element
                // controls-inside-link-activation.tentative, popovers/label-in-invoker).
                // The rest of the event's path as dispatched. A checkbox or radio (only a script
                // puts a label in one) was never pre-activated: the click stops there.
                let next = {
                    let dom = page.dom.borrow();
                    let trusted = ev.state.borrow().is_trusted;
                    rest.iter()
                        .position(|&n| {
                            let skipped = trusted && dom.is_disabled(n).unwrap_or(false);
                            !skipped && has_activation_behavior(&dom, n)
                        })
                        .filter(|&i| {
                            local(&dom, rest[i]).as_deref() != Some("input")
                                || !matches!(dom.input_type(rest[i]), Ok(InputType::Checkbox | InputType::Radio))
                        })
                };
                match next {
                    Some(i) => run_activation_behavior(page, rest[i], LegacyPreActivation::None, target, ev, &rest[i + 1..]),
                    None => false,
                }
            }
        }
        "summary" => {
            let mut suppressed = !page.dom.borrow().is_details_summary(el);
            if !suppressed {
                let dom = page.dom.borrow();
                let mut cur = Some(target);
                while let Some(n) = cur.filter(|&n| n != el) {
                    if swallows_label_click(&dom, n) {
                        suppressed = true;
                        break;
                    }
                    cur = dom.parent(n).ok().flatten();
                }
            }
            if suppressed {
                return false;
            }
            let details = page.dom.borrow().parent(el).ok().flatten();
            // pyro-dom queues the `toggle` event of the attribute change.
            if let Some(d) = details {
                let _ = page.dom.borrow_mut().toggle_attribute(d, "open", None);
            }
            true
        }
        _ => {
            let (submit, disabled, form) = {
                let dom = page.dom.borrow();
                let submit = dom.has_submit_behavior(el) && dom.is_form_associated(el);
                let disabled = submit
                    && (dom.is_disabled(el).unwrap_or(false)
                        || page.submit_behaviors.borrow().get(&el).is_some_and(|b| b.disabled.get()));
                let form = if submit && !disabled { dom.face_form(el) } else { None };
                (submit, disabled, form)
            };
            if !submit {
                return false;
            }
            if !disabled {
                if let Some(f) = form {
                    submit_form(page, f, Some(el), true);
                }
            }
            true
        }
    }
}

fn radio_group_checked(dom: &Dom, el: NodeId) -> Vec<NodeId> {
    let Some(name) = dom.get_attribute(el, "name").ok().flatten().map(str::to_owned) else { return Vec::new() };
    let Ok(root) = dom.root_node(el, false) else { return Vec::new() };
    let form = dom.form_owner(el).ok().flatten();
    dom.descendants(root)
        .map(|d| {
            d.filter(|&n| {
                n != el
                    && local(dom, n).as_deref() == Some("input")
                    && dom.input_type(n).ok() == Some(InputType::Radio)
                    && dom.get_attribute(n, "name").ok().flatten() == Some(name.as_str())
                    && dom.form_owner(n).ok().flatten() == form
                    && dom.checked(n).unwrap_or(false)
            })
            .collect()
        })
        .unwrap_or_default()
}

/// The "selected coordinate" an activated `<input type=image>` submits
/// (HTML "constructing the entry list"): the click's position relative to the
/// image's border box, floored, as Chrome computes it; (0, 0) for a click
/// without a position (`click()` and keyboard activation, which set
/// `pointerId` -1). `None` for every other submitter.
fn image_button_coordinate(page: &Rc<PageDom>, el: NodeId, ev: &EventData) -> Option<((i64, i64), (f64, f64))> {
    {
        let dom = page.dom.borrow();
        if local(&dom, el).as_deref() != Some("input") || dom.input_type(el).ok()? != InputType::Image {
            return None;
        }
    }
    let (client_x, client_y, positionless) = {
        let f = ev.fields.borrow();
        (f.client_x, f.client_y, f.pointer_id == -1)
    };
    if positionless || !matches!(ev.iface, EventInterface::MouseEvent | EventInterface::PointerEvent) {
        return Some(((0, 0), (0.0, 0.0)));
    }
    let layout = page.layout();
    let dom = page.dom.borrow();
    let rect = layout.bounding_client_rect(&dom, el).layout_units();
    // The exact pair is `offsetX`/`offsetY` (from the padding edge, as `event::mouse_offset`).
    let raw = layout.bounding_client_rect(&dom, el);
    let exact = (
        client_x - raw.left() - layout.client_left(&dom, el),
        client_y - raw.top() - layout.client_top(&dom, el),
    );
    Some((((client_x - rect.left()).floor() as i64, (client_y - rect.top()).floor() as i64), exact))
}

/// `HTMLElement.click()`: synthetic (untrusted) PointerEvent click. As in
/// browsers (and upstream Html.zig), `detail` is 0, `pointerId` is -1 and
/// `pointerType` is empty; libraries such as React Aria rely on `detail == 0`
/// to recognise a virtual click.
pub fn element_click(page: &Rc<PageDom>, el: NodeId) {
    click_with_trust(page, el, false);
}

/// A click whose `isTrusted` follows the event that caused it (a label
/// forwarding a user's click to its control, as Chrome does).
fn click_with_trust(page: &Rc<PageDom>, el: NodeId, trusted: bool) {
    click_like(page, el, trusted, None);
}

/// A label's click forwarded to its control: trusted when the user's was,
/// with its pointer type, id, primariness and click count (as Chrome).
fn forward_click(page: &Rc<PageDom>, el: NodeId, from: &EventData) -> bool {
    let trusted = from.state.borrow().is_trusted;
    click_like(page, el, trusted, Some(from))
}

fn click_like(page: &Rc<PageDom>, el: NodeId, trusted: bool, from: Option<&EventData>) -> bool {
    // HTML click(): a disabled form control does nothing. As in Chromium, a disabled
    // `<fieldset>` is not one here: its click is dispatched (WPT disabled-elements
    // fieldset-event-propagation).
    let disabled_control = {
        let dom = page.dom.borrow();
        dom.is_disabled(el).unwrap_or(false)
            && !dom.element(el).is_ok_and(|e| e.is_html() && &*e.name.local == "fieldset")
    };
    if disabled_control {
        return false;
    }
    if !page.begin_click(el) {
        return false; // click in progress flag
    }
    let ev = EventCore::new(page, EventInterface::PointerEvent, "click", true, true, true);
    {
        let mut f = ev.fields.borrow_mut();
        f.pointer_id = -1;
        if let Some(from) = from {
            let src = from.fields.borrow();
            f.pointer_id = src.pointer_id;
            f.pointer_type = src.pointer_type.clone();
            f.is_primary = src.is_primary;
            f.detail = src.detail;
        }
    }
    ev.state.borrow_mut().is_trusted = trusted;
    let not_canceled = dispatch_with_activation(page, el, &ev);
    page.end_click(el);
    not_canceled
}

/// Controls a Space keyup clicks: buttons, checkable inputs and details summaries.
fn space_clickable(dom: &Dom, el: NodeId) -> bool {
    if dom.is_disabled(el).unwrap_or(false) {
        return false;
    }
    match local(dom, el).as_deref() {
        Some("button" | "menuitem" | "menuitemcheckbox" | "menuitemradio") => true,
        Some("summary") => dom.is_details_summary(el),
        // The default summary of a details with none (`default_summary_stop`).
        Some("details") => dom.is_summaryless_details(el),
        Some("input") => matches!(
            dom.input_type(el),
            Ok(InputType::Checkbox
                | InputType::Radio
                | InputType::Submit
                | InputType::Image
                | InputType::Reset
                | InputType::Button)
        ),
        _ => dom.has_submit_behavior(el) && dom.is_form_associated(el),
    }
}

/// The simulated click a keyboard activation dispatches: trusted, `detail`
/// 0, `pointerId` -1, empty `pointerType`.
fn keyboard_click(page: &Rc<PageDom>, el: NodeId) {
    if !space_clickable(&page.dom.borrow(), el) || !page.begin_click(el) {
        return;
    }
    let ev = EventCore::trusted(page, EventInterface::PointerEvent, "click", true, true);
    ev.state.borrow_mut().composed = true;
    ev.fields.borrow_mut().pointer_id = -1;
    let not_canceled = dispatch_with_activation(page, el, &ev);
    // A details with no `<summary>`: the key press clicks its UA default summary, whose
    // activation behavior toggles `open` (a click elsewhere inside the details does not, so this
    // is not an activation behavior of the details itself). pyro-dom queues the `toggle` event.
    if not_canceled && page.dom.borrow().is_summaryless_details(el) {
        let _ = page.dom.borrow_mut().toggle_attribute(el, "open", None);
    }
    page.end_click(el);
}

fn follow_hyperlink(page: &Rc<PageDom>, el: NodeId) {
    let owner = page
        .dom
        .borrow()
        .node_document(el)
        .ok()
        .and_then(|d| crate::custom::document_page(page, d))
        .unwrap_or_else(|| page.clone());
    let page = &owner;
    if !page.is_fully_active() {
        return;
    }
    let (url, target, noopener, referrer_policy, pings) = {
        let dom = page.dom.borrow();
        // An `<area>` that is not connected is not followed (its activation behavior needs it
        // in the document, as Chromium checks); an `<a>` is.
        let area = dom.element(el).is_ok_and(|e| e.is_html() && &*e.name.local == "area");
        if area && !dom.is_connected(el).unwrap_or(false) {
            return;
        }
        let Some(href) = dom.get_attribute(el, "href").ok().flatten().or_else(|| svg_link_href(&dom, el)) else {
            return;
        };
        let url = crate::html::resolve_url(&dom, el, href);
        if ::url::Url::parse(&url).is_ok_and(|p| pyro_net::is_potentially_dangling_markup(href, &p)) {
            return;
        }
        let pings = hyperlink_pings(&dom, el);
        // HTML "download the hyperlink": a `download` link to a blob:, data:
        // or same-origin URL downloads instead of navigating (browsers ignore
        // the attribute cross-origin).
        if let Some(filename) = dom.get_attribute(el, "download").ok().flatten().map(str::to_owned) {
            // The document's own origin, which an `about:srcdoc` or `about:blank` document has
            // from its creator (its URL says none): the attribute is honoured for a link in a
            // srcdoc frame to its embedder's origin (WPT iframe_sandbox_anchor_download_block_downloads).
            let doc_origin = crate::storage::document_origin(page);
            let same_origin = |a: &str| match ::url::Url::parse(a) {
                Ok(a) => a.origin().is_tuple() && doc_origin.as_deref() == Some(a.origin().ascii_serialization().as_str()),
                _ => false,
            };
            if url.starts_with("blob:") || url.starts_with("data:") || same_origin(&url) {
                // Bytes are captured now: pages revoke blob URLs right after click().
                let data = if url.starts_with("blob:") {
                    match page.blob_url(&url) {
                        Some(entry) => Some(entry),
                        None => return,
                    }
                } else if url.starts_with("data:") {
                    match ::url::Url::parse(&url).ok().as_ref().and_then(pyro_net::data_url::parse) {
                        Some((mime, bytes)) => Some((bytes, mime)),
                        None => return,
                    }
                } else {
                    None
                };
                drop(dom);
                if let Some(pings) = pings {
                    send_pings(page, pings, &url, None);
                }
                page.download(crate::page::DownloadRequest {
                    url,
                    filename,
                    data,
                    source: Some(el),
                    user_initiated: user_initiated_navigation(),
                });
                return;
            }
        }
        // Without a target of its own (or an empty one, as browsers treat it), the first
        // `<base target>`'s.
        let own = dom.get_attribute(el, "target").ok().flatten().filter(|t| !t.is_empty()).map(str::to_owned);
        let target = own.or_else(|| dom.node_document(el).ok().and_then(|doc| dom.base_target(doc))).map(|t| {
            // HTML "get an element's target": dangling markup (ASCII tab/newline + '<') resets to "_blank".
            if t.contains('<') && t.bytes().any(|b| matches!(b, b'\t' | b'\n' | b'\r')) {
                "_blank".to_owned()
            } else {
                t
            }
        });
        // HTML "get an element's noopener": rel=noopener/noreferrer, or `_blank` without
        // rel=opener. A link to a named target keeps its opener.
        let rel = dom.get_attribute(el, "rel").ok().flatten().unwrap_or_default();
        let noopener = crate::window::element_noopener(rel, target.as_deref());
        // `rel=noreferrer`, else the link's `referrerpolicy` state.
        let referrer_policy = pyro_net::ReferrerPolicy::of_link(
            dom.get_attribute(el, "rel").ok().flatten(),
            dom.get_attribute(el, "referrerpolicy").ok().flatten(),
        );
        (url, target, noopener, referrer_policy, pings)
    };
    if let Some(pings) = pings {
        send_pings(page, pings, &url, referrer_policy);
    }
    let popup = crate::window::element_popup_ticket(page, target.as_deref(), noopener, &url);
    page.navigate(crate::page::NavigationRequest {
        url,
        target,
        method: "GET".into(),
        body: None,
        content_type: None,
        opener: popup.is_some(),
        popup,
        window_features: Default::default(),
        referrer_policy,
        source: Some(el),
        form_entries: None,
        replace: false,
        user_initiated: user_initiated_navigation(),
        creator_base_url: None,
    });
}

/// An HTML `<a>`/`<area>`, SVG `<a>`, or MathML `<a>`'s `ping` URLs (http(s) only, resolved against
/// its base URL) and its document's URL; `None` without any.
fn hyperlink_pings(dom: &Dom, el: NodeId) -> Option<(Vec<pyro_net::Url>, Option<pyro_net::Url>)> {
    let e = dom.element(el).ok()?;
    let is_link = (e.is_html() && matches!(&*e.name.local, "a" | "area"))
        || ((e.name.ns == markup5ever::ns!(svg) || e.name.ns == markup5ever::ns!(mathml))
            && &*e.name.local == "a");
    if !is_link {
        return None;
    }
    let urls: Vec<pyro_net::Url> = e
        .attr("ping")?
        .split_ascii_whitespace()
        .filter_map(|token| pyro_net::Url::parse(&crate::html::resolve_url(dom, el, token)).ok())
        .filter(|u| matches!(u.scheme(), "http" | "https"))
        .collect();
    if urls.is_empty() {
        return None;
    }
    let document = dom.node_document(el).ok().and_then(|d| dom.document_url_parsed(d).ok().flatten().cloned());
    Some((urls, document))
}

/// Hyperlink auditing for a followed link (`policy`: the link's own referrer
/// policy, else its document's).
fn send_pings(
    page: &Rc<PageDom>,
    (urls, document): (Vec<pyro_net::Url>, Option<pyro_net::Url>),
    target: &str,
    policy: Option<pyro_net::ReferrerPolicy>,
) {
    let policy = policy.unwrap_or_else(|| page.referrer_policy());
    crate::fetch::send_pings(page, urls, document, target, policy);
}

// ----- forms ------------------------------------------------------------------

/// Form submission algorithm (simplified HTML §4.10.21.3): `requestSubmit`
/// fires `submit` (with interactive validation), then navigates with the
/// form data set via the page hook.
pub fn submit_form(page: &Rc<PageDom>, form: NodeId, submitter: Option<NodeId>, request: bool) {
    let owner = page
        .dom
        .borrow()
        .node_document(form)
        .ok()
        .and_then(|d| crate::custom::document_page(page, d));
    let Some(owner) = owner else {
        return;
    };
    let page = &owner;
    // HTML "submit" step 1: a form that cannot navigate (it is not connected or
    // its node document is not fully active) is not submitted, and gets no `submit` event.
    if !page.is_fully_active() || !page.dom.borrow().is_connected(form).unwrap_or(false) {
        return;
    }
    // HTML "submit" step 3: a document with the sandboxed forms browsing context flag (a sandbox
    // without `allow-forms`) submits nothing, and fires no `submit` event.
    if page.forms_sandboxed() {
        return;
    }
    // HTML "submit" step 3, "firing submission events": a `submit` event's own listener asking
    // for another one (`requestSubmit()`) is dropped. `submit()` fires no event and is not
    // dropped, as in Chrome (`HTMLFormElement::PrepareForSubmission` alone is guarded): inside
    // the `submit` listener of a canceled event it is the way to submit anyway, and it plans
    // a navigation that replaces the ones planned before it (WPT form-double-submit-*).
    let guarded = request;
    if guarded && !page.begin_submit(form) {
        return;
    }
    if !request {
        crate::webmcp::on_js_form_submit(page, form);
    }
    let proceed = if request {
        let novalidate = {
            let dom = page.dom.borrow();
            dom.has_attribute(form, "novalidate").unwrap_or(false)
                || submitter.is_some_and(|s| {
                    dom.has_attribute(s, "formnovalidate").unwrap_or(false)
                        || page.submit_behaviors.borrow().get(&s).is_some_and(|b| b.form_no_validate.get())
                })
        };
        // Validating the form gives its controls user validity, so the
        // invalid ones match `:user-invalid` from here on.
        if !novalidate {
            let _ = page.dom.borrow_mut().set_form_user_validity(form);
        }
        if !novalidate && !crate::validity::check_form(page, form, true) {
            false
        } else {
            let ev = EventCore::trusted(page, EventInterface::SubmitEvent, "submit", true, true);
            // Composed, as Chrome fires it (WPT SubmitEvent.window: submit from a shadow tree).
            ev.state.borrow_mut().composed = true;
            let tool_uuid = crate::webmcp::on_submit_begin(page, form, submitter);
            {
                let mut fields = ev.fields.borrow_mut();
                fields.submitter = submitter.and_then(|s| key_of(page, s));
                if let Some(uuid) = tool_uuid {
                    fields.agent_invoked = true;
                    fields.tool_exec_uuid = Some(uuid);
                }
            }
            let ok = match key_of(page, form) {
                Some(k) => fire(page, k, &ev),
                None => false,
            };
            if let Some(uuid) = tool_uuid {
                let responded = ev.fields.borrow().tool_responded;
                crate::webmcp::on_submit_end(page, form, uuid, ok, responded);
            }
            ok
        }
    } else {
        true
    };
    // HTML "submit" step 10: re-check after firing `submit` (e.g. `onsubmit` removed the form
    // or deactivated its document).
    if proceed && (!page.is_fully_active() || !page.dom.borrow().is_connected(form).unwrap_or(false)) {
        return;
    }
    let dialog = proceed && crate::popover::is_dialog_method(page, form, submitter);
    if dialog {
        crate::popover::submit_dialog(page, form, submitter);
    } else if proceed {
        let req = crate::formdata::form_submission(page, form, submitter);
        if let Some(req) = req {
            page.plan_form_navigation(form, req, request);
        }
    }
    if guarded {
        page.end_submit(form);
    }
}

/// `form.reset()`: fires `reset`, then restores default values.
pub fn reset_form(page: &Rc<PageDom>, form: NodeId) {
    reset_form_with(page, form, false);
}

/// The activation behavior of a reset button: as `form.reset()`, but the click is not a
/// [CEReactions] call, so the `formResetCallback`s run from the backup element queue, in a
/// microtask.
pub fn reset_form_by_activation(page: &Rc<PageDom>, form: NodeId) {
    reset_form_with(page, form, true);
}

fn reset_form_with(page: &Rc<PageDom>, form: NodeId, backup_queue: bool) {
    if !fire_simple(page, form, "reset", true, true) {
        return;
    }
    crate::webmcp::on_form_reset(page, form);
    // The form's resettable elements: those it owns anywhere in its tree
    // (`form=` associates controls outside it), and the options of its
    // selects.
    let controls: Vec<NodeId> = {
        let dom = page.dom.borrow();
        let mut out = Vec::new();
        for n in dom.owned_form_elements(form).unwrap_or_default() {
            if matches!(local(&dom, n).as_deref(), Some("input" | "select" | "textarea" | "output")) {
                out.push(n);
                if local(&dom, n).as_deref() == Some("select") {
                    out.extend(dom.select_options(n).unwrap_or_default());
                }
            }
        }
        out
    };
    let mut dom = page.dom.borrow_mut();
    for &c in &controls {
        // `<output>`'s reset: its text becomes its default value.
        if local(&dom, c).as_deref() == Some("output") {
            let _ = dom.reset_output(c);
            continue;
        }
        let _ = dom.reset_control(c);
        // A file input's selected files are emptied.
        if dom.input_type(c).ok() == Some(InputType::File) && local(&dom, c).as_deref() == Some("input") {
            page.clear_input_files(c);
        }
    }
    // A select's reset updates its selectedcontent elements.
    for &c in &controls {
        if local(&dom, c).as_deref() == Some("select") {
            let _ = dom.selectedcontent_after_reset(c);
        }
    }
    // Form-associated custom elements reset themselves (formResetCallback).
    if !backup_queue {
        let _ = dom.enqueue_form_reset(form);
        return;
    }
    let targets = dom.form_reset_targets(form).unwrap_or_default();
    drop(dom);
    if targets.is_empty() {
        return;
    }
    let Some(realm) = page.main_world_realm() else { return };
    let Ok(s) = realm.scope() else { return };
    let weak = Rc::downgrade(page);
    let queued = s.then(
        s.undefined(),
        move |_, _| {
            if let Some(page) = weak.upgrade() {
                if let Ok(mut dom) = page.dom.try_borrow_mut() {
                    dom.enqueue_form_reset_for(&targets);
                }
                crate::custom::run_reactions(&page);
            }
        },
        |_, _| {},
    );
    if let Err(error) = queued {
        s.report_exception(&error);
    }
}

// ----- keyboard ---------------------------------------------------------------------

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct Modifiers {
    pub alt: bool,
    pub ctrl: bool,
    pub meta: bool,
    pub shift: bool,
}

impl Modifiers {
    /// CDP bit field: Alt=1, Ctrl=2, Meta/Command=4, Shift=8.
    pub fn from_cdp(bits: u32) -> Self {
        Modifiers { alt: bits & 1 != 0, ctrl: bits & 2 != 0, meta: bits & 4 != 0, shift: bits & 8 != 0 }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum KeyKind {
    /// keydown (+ keypress and text insertion when `text` is non-empty).
    KeyDown,
    /// keydown only.
    RawKeyDown,
    /// keypress + text insertion.
    Char,
    KeyUp,
}

#[derive(Clone, Debug, Default)]
pub struct KeyInput {
    pub key: String,
    pub code: String,
    pub text: String,
    pub modifiers: Modifiers,
    pub location: u32,
    pub auto_repeat: bool,
    pub key_code: u32,
    /// CDP `commands`: the macOS editing commands of the key (Playwright
    /// sends them on macOS), run in place of its default action.
    pub commands: Vec<String>,
}

/// Element receiving key events: focused element, else body/document element.
pub fn key_target(page: &PageDom) -> Option<NodeId> {
    let dom = page.dom.borrow();
    let doc = page.document();
    dom.focused(doc)
        .ok()
        .flatten()
        .or_else(|| dom.body(doc).ok().flatten())
        .or_else(|| dom.document_element(doc).ok().flatten())
}

fn key_event(page: &Rc<PageDom>, ty: &str, k: &KeyInput, char_code: u32) -> EventData {
    let ev = EventCore::trusted(page, EventInterface::KeyboardEvent, ty, true, true);
    {
        let mut f = ev.fields.borrow_mut();
        f.key = k.key.clone();
        f.code = k.code.clone();
        f.location = k.location;
        f.repeat = k.auto_repeat;
        f.key_code = if ty == "keypress" { char_code } else { k.key_code };
        f.char_code = if ty == "keypress" { char_code } else { 0 };
        f.ctrl_key = k.modifiers.ctrl;
        f.shift_key = k.modifiers.shift;
        f.alt_key = k.modifiers.alt;
        f.meta_key = k.modifiers.meta;
    }
    ev
}

/// CDP `Input.dispatchKeyEvent`.
pub fn dispatch_key(page: &Rc<PageDom>, kind: KeyKind, k: &KeyInput) {
    if matches!(kind, KeyKind::KeyDown | KeyKind::RawKeyDown | KeyKind::KeyUp) {
        let down = !matches!(kind, KeyKind::KeyUp);
        let mut mods = k.modifiers;
        match k.key.as_str() {
            "Shift" => mods.shift = down,
            "Control" => mods.ctrl = down,
            "Alt" => mods.alt = down,
            "Meta" => mods.meta = down,
            _ => {}
        }
        if let Some(p) = page.pointer.borrow_mut().as_mut() {
            p.modifiers = mods;
        }
    }
    if !accepts_keyboard(page) {
        return;
    }
    // Escape is an ordinary key here: leaving a pointer lock on Escape is the browser UI's handling, which
    // `Input.dispatchKeyEvent` bypasses (headless Chrome delivers the key to the page and stays locked).
    let doc = page.document();
    let Some(target) = key_target(page) else { return };
    let Some(tkey) = key_of(page, target) else { return };
    // HTML activation-triggering input: a keydown other than Escape.
    if matches!(kind, KeyKind::KeyDown | KeyKind::RawKeyDown) && k.key != "Escape" {
        page.notify_input_activation();
    }
    match kind {
        KeyKind::KeyDown | KeyKind::RawKeyDown => {
            if !(k.modifiers.ctrl || k.modifiers.meta || k.modifiers.alt) {
                // Keyboard use makes focus visible, the current focus too.
                page.pointer_modality.set(false);
                let _ = page.dom.borrow_mut().set_focus_visible(doc, true);
            }
            let down_target = target;
            let ok = crate::target::unheard_input(page, "keydown", tkey, true, Some(k.code.as_str())) || fire(page, tkey, &key_event(page, "keydown", k, 0));
            if !ok {
                if k.key == "Escape" {
                    crate::fullscreen::escape_key(page, true, true);
                }
                return;
            }
            if page.document() != doc || !accepts_keyboard(page) {
                return;
            }
            let Some(target) = key_target(page) else { return };
            if is_text_control(&page.dom.borrow(), target) && !live_rendered_element(page, doc, target) {
                return;
            }
            if accesskey_action(page, doc, k) {
                return;
            }
            if !(k.modifiers.ctrl || k.modifiers.meta || k.modifiers.alt) && multifield_key_action(page, target, k) {
                return;
            }
            if !(k.modifiers.ctrl || k.modifiers.meta || k.modifiers.alt)
                && (crate::combobox::key_action(page, target, &k.key, k.modifiers)
                    || select_picker_key(page, target, &k.key)
                    || base_listbox_key(page, target, &k.key))
            {
                return;
            }
            if k.key == " " && target == down_target && space_clickable(&page.dom.borrow(), target) {
                // Browsers mark the control active on Space keydown and click
                // it on the matching keyup (Blink KeyboardClickableInputTypeView).
                page.space_target.set(Some(target));
                // Only the control itself is `:active`, not its ancestors (a press makes the chain).
                let mut restyle = page.layout.try_borrow().map_or(true, |l| l.style().active_styled());
                let mut dom = page.dom.borrow_mut();
                if !restyle {
                    let prev = dom.activated(doc);
                    restyle = has_select_ancestor(&dom, prev) || has_select_ancestor(&dom, Some(target));
                }
                let _ = dom.set_activated_alone(doc, Some(target), restyle);
            }
            // A focusgroup's arrow, Home and End keys move focus before the editing commands the
            // key carries (`moveRight`, ...) are run: those only act in editable content, which
            // keeps its keys (`is_directional_input_handler`).
            if !(k.modifiers.alt || k.modifiers.ctrl || k.modifiers.meta || k.modifiers.shift)
                && (focusgroup_key_action(page, target, &k.key) || menu_key_action(page, target, &k.key))
            {
                return;
            }
            // A tabs-mode `::scroll-marker` group also takes arrow keys before Playwright's macOS
            // editing commands (`moveRight`, ...) turn them into viewport/container scrolls.
            if !(k.modifiers.alt || k.modifiers.ctrl || k.modifiers.meta || k.modifiers.shift)
                && scroll_marker_key_action(page, target, &k.key)
            {
                return;
            }
            // So do the value-changing keys of form controls (radio buttons, range and number
            // inputs, selects): those commands would move a caret instead.
            if !(k.modifiers.alt || k.modifiers.ctrl || k.modifiers.meta) && control_key_action(page, target, &k.key) {
                return;
            }
            // Outside editable content a caret command (`moveDown`, `pageDown`, ... which Playwright
            // sends with the key on macOS) moves nothing: the key scrolls instead, as it does on the
            // platforms that send no commands. (Shift+arrow, which extends the selection, is no scroll key.)
            // (A command that extends the selection acts outside editable content too: Chrome runs
            // it, so the key does not scroll; `moveRight` and the like are not enabled there.)
            let extends = k.commands.iter().any(|c| c.to_ascii_lowercase().ends_with("andmodifyselection"));
            if k.text.is_empty() && !k.commands.is_empty() && !extends && space_scrolls(page, target) && keyboard_scroll(page, k) {
                return;
            }
            if !(k.modifiers.alt || k.modifiers.ctrl || k.modifiers.meta) {
                match k.key.as_str() {
                    "Backspace" if crate::edit_context::handle_delete(page, target, true) => return,
                    "Delete" if crate::edit_context::handle_delete(page, target, false) => return,
                    _ => {}
                }
            }
            if k.text.is_empty()
                && !k.commands.is_empty()
                && crate::edit_commands::run_commands(page, target, &k.commands)
            {
                if k.key == "Backspace" {
                    crate::combobox::on_focus(page, target);
                }
                return;
            }
            if kind == KeyKind::KeyDown && !k.text.is_empty() && !shortcut(k) {
                press_char(page, target, k);
            } else {
                default_key_action(page, target, k);
            }
        }
        KeyKind::Char => press_char(page, target, k),
        KeyKind::KeyUp => {
            if k.key == "Escape" {
                crate::fullscreen::escape_key(page, false, false);
            }
            let ok = crate::target::unheard_input(page, "keyup", tkey, true, Some(k.code.as_str())) || fire(page, tkey, &key_event(page, "keyup", k, 0));
            if k.key == " " && page.space_target.get().is_some() {
                set_active(page, doc, None);
            }
            if k.key == " "
                && page.space_target.take() == Some(target)
                && ok
                && page.document() == doc
                && accepts_keyboard(page)
                && key_target(page) == Some(target)
            {
                keyboard_click(page, target);
            }
        }
    }
}

/// Ctrl or Meta (without Alt) makes a key a shortcut: no keypress and no
/// text, as in Chromium.
fn shortcut(k: &KeyInput) -> bool {
    (k.modifiers.ctrl || k.modifiers.meta) && !k.modifiers.alt
}

fn press_char(page: &Rc<PageDom>, target: NodeId, k: &KeyInput) {
    if shortcut(k) {
        return;
    }
    let code = k.text.chars().next().map_or(0, |c| c as u32);
    let Some(tkey) = key_of(page, target) else { return };
    let doc = page.document();
    let ok = crate::target::unheard(page, "keypress") || fire(page, tkey, &key_event(page, "keypress", k, code));
    if !ok || page.document() != doc || !accepts_keyboard(page) {
        return;
    }
    let Some(target) = key_target(page) else { return };
    if is_text_control(&page.dom.borrow(), target) && !live_rendered_element(page, doc, target) {
        return;
    }
    if k.modifiers.ctrl || k.modifiers.meta {
        return;
    }
    if crate::edit_context::handle_text_input(page, target, &k.text) {
        return;
    }
    if let Some(host) = editing_host_of(page, target) {
        if k.key == " " && space_clickable(&page.dom.borrow(), target) {
            return;
        }
        if (k.text == "\r" || k.text == "\n") && k.modifiers.shift {
            crate::editing::insert_line_break(page, host);
        } else if k.text == "\r" || k.text == "\n" {
            crate::editing::enter(page, host);
        } else {
            crate::editing::insert_text(page, host, &k.text);
        }
        return;
    }
    if k.text == "\r" || k.text == "\n" {
        enter_key(page, target);
    } else if is_multifield_input(&page.dom.borrow(), target) {
        return;
    } else if !select_typeahead(page, target, &k.text)
        && !menu_typeahead(page, target, &k.text)
        && !(k.key == " " && space_scrolls(page, target) && keyboard_scroll(page, k))
    {
        // (Space that activates nothing and is no text scrolls by a page: Chrome's
        // `DefaultSpaceEventHandler`, a keypress default action.)
        insert_text_at(page, target, &k.text);
    }
}

/// The contenteditable host the focused element edits, if any.
fn editing_host_of(page: &PageDom, target: NodeId) -> Option<NodeId> {
    // A text control (`<input>` text/password/etc., `<textarea>`) handles typing as a text
    // control even when it is also an editing host (`contenteditable`).
    if crate::editing::is_text_entry_control(&page.dom.borrow(), target) {
        return None;
    }
    // In a designMode document typing goes where the selection is (the focus stays on the body
    // or the document): the editing host of the selection's start, when it is in the document.
    let design = {
        let dom = page.dom.borrow();
        dom.node_document(target).ok().filter(|&doc| dom.design_mode(doc))
    };
    if let Some(doc) = design {
        let Some((start, _)) = crate::editing::selection_range(page) else {
            // pyro: no selection yet (none is made by turning designMode on, as in Blink): typing
            // inserts nothing, until a click or a script places one.
            return None;
        };
        let dom = page.dom.borrow();
        return (dom.node_document(start.0).ok() == Some(doc))
            .then(|| crate::editing::editing_host(&dom, start.0))
            .flatten();
    }
    let dom = page.dom.borrow();
    let host = crate::editing::editing_host(&dom, target)?;
    drop(dom);
    if let Some((start, end)) = crate::editing::selection_range(page) {
        let dom = page.dom.borrow();
        if let Some(sel_host) = crate::editing::editing_host(&dom, start.0) {
            if sel_host != host
                && (dom.contains(host, sel_host).unwrap_or(false)
                    || (dom.design_mode(page.document()) && dom.contains(sel_host, host).unwrap_or(false)))
                && crate::editing::editing_host(&dom, end.0) == Some(sel_host)
            {
                return Some(sel_host);
            }
        }
    }
    Some(host)
}

/// Default actions for keys in a contenteditable host.
fn editing_key_action(page: &Rc<PageDom>, host: NodeId, k: &KeyInput) {
    use crate::editing;
    match k.key.as_str() {
        "Backspace" => editing::delete(page, host, true),
        "Delete" => editing::delete(page, host, false),
        "Enter" => editing::enter(page, host),
        "Tab" => focus_next(page, host, k.modifiers.shift),
        "a" | "A" if k.modifiers.ctrl || k.modifiers.meta => {
            if crate::edit_commands::selectstart_if_collapsed(page, host) {
                editing::select_all(page, host);
            }
        }
        "ArrowLeft" | "ArrowRight" | "Home" | "End" => editing::move_caret(page, host, &k.key, k.modifiers.shift),
        _ => {}
    }
}

/// Chromium's `SearchInputType::HandleKeydownEvent`: Escape empties an
/// enabled, writable `<input type=search>` that has a value, fires `input`
/// (the field has focus, so `change` waits for the blur) and then `search`.
fn clear_search_field(page: &Rc<PageDom>, el: NodeId) -> bool {
    {
        let mut dom = page.dom.borrow_mut();
        let search = local(&dom, el).as_deref() == Some("input")
            && dom.input_type(el).ok() == Some(InputType::Search)
            && !dom.is_disabled(el).unwrap_or(true)
            && !dom.has_attribute(el, "readonly").unwrap_or(false);
        if !search || dom.value(el).map_or(true, |v| v.is_empty()) || dom.set_value(el, "").is_err() {
            return false;
        }
        if let Ok(c) = dom.control_state_mut(el) {
            c.edited_since_focus = true;
        }
    }
    fire_simple(page, el, "input", true, false);
    fire_simple(page, el, "search", true, false);
    true
}

/// Default actions for non-text keys on the focused element.
fn default_key_action(page: &Rc<PageDom>, target: NodeId, k: &KeyInput) {
    // Escape in a filled search field clears it first (Chromium's
    // SearchInputType: `input`, then `search`); no close request follows.
    if k.key == "Escape" && clear_search_field(page, target) {
        return;
    }
    // The lose interest hotkey: invokers with interest lose it at once (the key is then taken).
    if k.key == "Escape" && crate::interest::lose_interest_hotkey(page) {
        return;
    }
    // A close request: the newest open dialog or auto popover closes.
    if k.key == "Escape" && crate::popover::close_request(page) {
        return;
    }
    if k.key == "Escape" && crate::fullscreen::escape_key(page, true, false) {
        return;
    }
    // Word/line movement and deletion, clipboard and undo shortcuts,
    // Shift+Enter and line keys in editable content.
    if !(k.modifiers.alt || k.modifiers.ctrl || k.modifiers.meta) {
        match k.key.as_str() {
            "Backspace" if crate::edit_context::handle_delete(page, target, true) => return,
            "Delete" if crate::edit_context::handle_delete(page, target, false) => return,
            _ => {}
        }
    }
    if crate::edit_commands::key_action(page, target, k) {
        return;
    }
    if let Some(host) = editing_host_of(page, target) {
        editing_key_action(page, host, k);
        return;
    }
    if !(k.modifiers.alt || k.modifiers.ctrl || k.modifiers.meta) && control_key_action(page, target, &k.key) {
        return;
    }
    if !(k.modifiers.alt || k.modifiers.ctrl || k.modifiers.meta || k.modifiers.shift)
        && (focusgroup_key_action(page, target, &k.key) || menu_key_action(page, target, &k.key))
    {
        return;
    }
    let editable = is_text_control(&page.dom.borrow(), target);
    match k.key.as_str() {
        "Backspace" if editable => delete(page, target, "deleteContentBackward", true),
        "Delete" if editable => delete(page, target, "deleteContentForward", false),
        "Enter" => enter_key(page, target),
        "Tab" => focus_next(page, target, k.modifiers.shift),
        "a" | "A" if editable && (k.modifiers.ctrl || k.modifiers.meta) => {
            {
                let mut dom = page.dom.borrow_mut();
                if let Ok(v) = dom.value(target) {
                    let _ = dom.set_selection_range(target, 0, pyro_dom::dom::utf16_len(&v));
                }
            }
            crate::editing::queue_control_selectionchange(page, target);
        }
        "ArrowLeft" | "ArrowRight" | "Home" | "End" if editable => move_caret(page, target, &k.key, k.modifiers.shift),
        // Outside editable content Home/End scroll the document (Chrome's
        // scrollToBeginningOfDocument / scrollToEndOfDocument).
        // The focused element's nearest scroller that can move, else the viewport.
        "Home" | "End" if !(k.modifiers.alt || k.modifiers.ctrl || k.modifiers.meta || k.modifiers.shift) => {
            keyboard_scroll(page, k);
        }
        "ArrowUp" | "ArrowDown"
            if !(k.modifiers.alt || k.modifiers.ctrl || k.modifiers.meta)
                && vertical_caret_control(&page.dom.borrow(), target) =>
        {
            move_caret_vertically(page, target, k.key == "ArrowUp", k.modifiers.shift)
        }
        "ArrowUp" | "ArrowDown" | "ArrowLeft" | "ArrowRight" | "PageUp" | "PageDown" | " " => {
            keyboard_scroll(page, k);
        }
        _ => {}
    }
}

/// pyro: an arrow key while a `::scroll-marker` has the focus (tabs mode; the focused element is
/// the marker group's scroll container) moves to the next or previous marker and activates it
/// (CSS Overflow 5 § 3.2: the arrow keys cycle through the markers). Whether the key was taken.
fn scroll_marker_key_action(page: &Rc<PageDom>, target: NodeId, key: &str) -> bool {
    let arrow = match key {
        "ArrowUp" => (0, -1),
        "ArrowDown" => (0, 1),
        "ArrowLeft" => (-1, 0),
        "ArrowRight" => (1, 0),
        _ => return false,
    };
    if page.dom.borrow().marker_focus(page.document()).map(|(owner, _)| owner) != Some(target) {
        return false;
    }
    let moved = page.layout.borrow_mut().step_scroll_marker(&page.dom.borrow(), target, arrow);
    for scrolled in moved.unwrap_or_default() {
        let node = match scrolled {
            pyro_dom::layout::ScrollTarget::Viewport => None,
            pyro_dom::layout::ScrollTarget::Container(node) => Some(node),
        };
        crate::layout_api::fire_scroll(page, node);
    }
    true
}

/// pyro: a primary press on a scroll pseudo-element's box: a `::scroll-marker` of a tabs-mode group
/// takes the focus (the group's scroll container is the focused element, `document.activeElement`,
/// and the active marker has `:focus`), a `::scroll-button()` focuses its scroll container (CSS
/// Overflow 5 § 2.2, § 3.2; WPT css-overflow `scroll-marker-activation-retains-focus`,
/// `scroll-button-focus-active-element`). Whether the press took the focus, which it then does
/// not take elsewhere.
fn scroll_pseudo_press_focus(page: &Rc<PageDom>, m: &MouseInput, target: NodeId, marker: Option<(NodeId, bool)>) -> bool {
    let doc = page.document();
    if let Some((owner, true)) = marker {
        page.pointer_modality.set(true);
        page.sequential_start.set(None);
        page.sequential_start_range.borrow_mut().take();
        page.sequential_start_column.set(None);
        focus_element_with_options(page, owner, true);
        let focused = page.dom.borrow().focused(doc).ok().flatten() == Some(owner);
        if focused {
            let _ = page.dom.borrow_mut().set_marker_focus(doc, Some(false));
        }
        return focused;
    }
    let button = {
        let dom = page.dom.borrow();
        let key = pyro_dom::snapshot::render_key(target);
        page.layout().synced_geometry_source(&dom).and_then(|g| g.scroll_button_hit(key, m.x, m.y))
    };
    if matches!(button, Some((_, true))) {
        page.pointer_modality.set(true);
        page.sequential_start.set(None);
        page.sequential_start_range.borrow_mut().take();
        page.sequential_start_column.set(None);
        focus_element_with_options(page, target, true);
        return page.dom.borrow().focused(doc).ok().flatten() == Some(target);
    }
    false
}

/// Whether a scroll key on key target `target` may scroll: not when the target takes the key itself
/// (a text control, editable content, `designMode`: Space as text, the arrows as caret movement).
/// (The DOM borrow ends before the scroll runs.)
fn space_scrolls(page: &PageDom, target: NodeId) -> bool {
    !is_directional_input_handler(&page.dom.borrow(), target)
}

/// How far a keyboard scroll goes (Chrome's scroll granularities).
#[derive(Copy, Clone, PartialEq, Eq)]
enum KeyScrollStep {
    /// An arrow key: `kPixelsPerLineStep` (40 CSS px).
    Line,
    /// PageUp, PageDown and Space: most of the scrollport.
    Page,
    /// Home and End: to the start or the end.
    Edge,
}

/// The default action of the keys that scroll (Chrome's `KeyboardEventManager` default handlers
/// and `ScrollManager::BubblingScroll`): an arrow key scrolls by a line (40px), PageUp, PageDown
/// and Space (Shift reverses) by a page along the block axis, Home and End to the start or end
/// of it. The scroll starts at the focused element, else at the last mouse press (or the
/// nearest ancestor of it still in the document), else at the viewport, and goes to the nearest
/// scroll container on the way up that can move in that direction (the viewport last); one that
/// is at its limit passes the scroll on unless its `overscroll-behavior` contains it. A scroller
/// with `scroll-behavior: smooth` animates, as for script. Returns whether the key is a scroll
/// key this applies to (a control that keeps the key, or one Space activates, is not).
fn keyboard_scroll(page: &Rc<PageDom>, k: &KeyInput) -> bool {
    if k.modifiers.ctrl || k.modifiers.alt || k.modifiers.meta {
        return false;
    }
    let shift = k.modifiers.shift;
    // (granularity, physical direction of an arrow, direction along the block axis).
    let (step, physical, block): (KeyScrollStep, (i32, i32), i32) = match (k.key.as_str(), shift) {
        ("ArrowUp", false) => (KeyScrollStep::Line, (0, -1), 0),
        ("ArrowDown", false) => (KeyScrollStep::Line, (0, 1), 0),
        ("ArrowLeft", false) => (KeyScrollStep::Line, (-1, 0), 0),
        ("ArrowRight", false) => (KeyScrollStep::Line, (1, 0), 0),
        ("PageUp", false) => (KeyScrollStep::Page, (0, 0), -1),
        ("PageDown", false) => (KeyScrollStep::Page, (0, 0), 1),
        (" ", shift) => (KeyScrollStep::Page, (0, 0), if shift { -1 } else { 1 }),
        ("Home", false) => (KeyScrollStep::Edge, (0, 0), -1),
        ("End", false) => (KeyScrollStep::Edge, (0, 0), 1),
        _ => return false,
    };
    let (start, root) = {
        let dom = page.dom.borrow();
        let doc = page.document();
        let root = dom.document_element(doc).ok().flatten();
        let start = match dom.focused(doc).ok().flatten() {
            Some(f) => {
                // The control keeps its keys (caret, value, picker), a button, checkbox or summary
                // takes Space.
                if is_directional_input_handler(&dom, f) || (k.key == " " && space_clickable(&dom, f)) {
                    return false;
                }
                Some(f)
            }
            None => LAST_PRESS.with(|c| {
                let c = c.borrow();
                let (owner, chain) = (*c).as_ref()?;
                if *owner != Rc::as_ptr(page) as usize {
                    return None;
                }
                let found = chain.iter().copied().find(|&n| dom.is_connected(n).unwrap_or(false));
                found
            }),
        };
        (start, root)
    };
    // (No borrow is held here: a smooth scroll starts its animation and queues the events.)
    let mut attempted = Vec::new();
    let mut moved_boxes = Vec::new();
    let _ = crate::layout_api::perform_scroll(page, crate::layout_api::ScrollBehavior::Smooth, &[], |dom, layout| {
        let moved = keyboard_scroll_write(dom, layout, start, root, step, physical, block, &mut attempted);
        moved_boxes = moved.clone();
        moved
    });
    // Pressing a scroll key stops an in-progress smooth scroll on the container/viewport it tried
    // to scroll even if that box is already at its scroll limit and did not move.
    for target in attempted {
        if !moved_boxes.contains(&target) {
            crate::smooth_scroll::cancel(page, target);
        }
    }
    true
}

/// The write of [`keyboard_scroll`]: walks up from `start` (`None`: straight to the viewport) and
/// scrolls the first scroll container that moves, else the viewport, returning the box it moved
/// (`None`: the viewport).
fn keyboard_scroll_write(
    dom: &Dom,
    layout: &mut pyro_dom::layout::Layout,
    start: Option<NodeId>,
    root: Option<NodeId>,
    step: KeyScrollStep,
    physical: (i32, i32),
    block: i32,
    attempted: &mut Vec<Option<NodeId>>,
) -> Vec<Option<NodeId>> {
    // The direction (dx, dy) of the scroll, each -1, 0 or 1, for a box of writing mode `wm`: a
    // block-axis key follows the box's block axis (horizontal in a vertical writing mode, toward
    // the left in `vertical-rl`).
    let direction = |wm: &str| -> (i32, i32) {
        if block == 0 {
            return physical;
        }
        if wm.starts_with("vertical") || wm.starts_with("sideways") {
            (if matches!(wm, "vertical-rl" | "sideways-rl") { -block } else { block }, 0)
        } else {
            (0, block)
        }
    };
    // Scrolls a box by `dir`, `size` being its scrollport on each axis: whether it moved.
    let scroll = |layout: &mut pyro_dom::layout::Layout, el: Option<NodeId>, dir: (i32, i32), size: (f64, f64)| -> bool {
        let amount = |d: i32, extent: f64, axis: pyro_dom::layout::Axis| -> Option<i32> {
            if d == 0 {
                return None;
            }
            Some(match step {
                // To the start: 0; to the end: as far as the box goes in the direction.
                KeyScrollStep::Edge => {
                    if block < 0 {
                        0
                    } else {
                        d.saturating_mul(i32::MAX)
                    }
                }
                KeyScrollStep::Line => 40 * d,
                // Chromium pages by 87.5% of the scrollport along the axis less `scroll-padding` (at least 1px).
                KeyScrollStep::Page => {
                    let pad = layout.scroll_padding_sum(dom, el, axis, extent);
                    d * ((extent * 0.875).round() - pad).max(1.0).min(i32::MAX as f64) as i32
                }
            })
        };
        let (l, t) = (
            amount(dir.0, size.0, pyro_dom::layout::Axis::Width),
            amount(dir.1, size.1, pyro_dom::layout::Axis::Height),
        );
        let edge = step == KeyScrollStep::Edge;
        let moved = match el {
            Some(el) if edge => layout.element_scroll_to(dom, el, l, t),
            Some(el) => layout.element_scroll_by(dom, el, l, t),
            None if edge => layout.window_scroll_to(dom, l, t),
            None => layout.window_scroll_by(dom, l, t),
        };
        if edge {
            layout.clear_scroll_direction(el);
        }
        moved
    };
    let mut cur = start;
    while let Some(e) = cur {
        if layout.is_root_container(dom, e) && !layout.body_potentially_scrollable(dom, e) {
            break;
        }
        let wm = layout.style().computed_value(dom, e, "writing-mode").unwrap_or_default();
        let dir = direction(wm.as_str());
        let axes = pyro_dom::style::ScrollAxes { x: dir.0 != 0, y: dir.1 != 0 };
        let scrolls = layout.style().overflow_axes(dom, e);
        if (axes.x && scrolls.x) || (axes.y && scrolls.y) {
            attempted.push(Some(e));
            let size = (layout.client_width(dom, e), layout.client_height(dom, e));
            if scroll(&mut *layout, Some(e), dir, size) {
                return vec![Some(e)];
            }
            if layout.contains_overscroll(dom, e, axes) {
                return Vec::new();
            }
        }
        cur = flat_parent_element(dom, e);
    }
    attempted.push(None);
    let wm = root.and_then(|r| layout.style().computed_value(dom, r, "writing-mode")).unwrap_or_default();
    let dir = direction(wm.as_str());
    let (w, h) = layout.window_size();
    if scroll(&mut *layout, None, dir, (w as f64, h as f64)) {
        vec![None]
    } else {
        Vec::new()
    }
}

/// An element that uses arrow keys itself (Chrome's focusgroup "key
/// conflict" elements): text controls, editable content, value-stepping
/// inputs, radio buttons, selects and media with controls. A focusgroup can
/// move focus onto one, but arrows do not move it away and Tab leaves it to
/// the adjacent item.
fn is_directional_input_handler(dom: &Dom, el: NodeId) -> bool {
    if is_text_control(dom, el) || crate::editing::editing_host(dom, el).is_some() {
        return true;
    }
    match local(dom, el).as_deref() {
        Some("select") => true,
        Some("input") => matches!(dom.input_type(el), Ok(InputType::Radio | InputType::Range | InputType::Number)),
        Some("video" | "audio") => dom.has_attribute(el, "controls").unwrap_or(false),
        _ => false,
    }
}

/// Scoped focusgroup arrow keys (Chrome's `FocusgroupController`): on a
/// focused focusgroup item, an arrow along an axis the owner allows moves
/// focus to the next or previous item (wrapping when the owner wraps), Home
/// and End to the first and last item. Arrows map to logical axes through the
/// focused item's own `writing-mode` and `direction` (an RTL item in an LTR
/// owner moves forward with ArrowLeft: WPT focusgroup
/// `mixed-ltr-rtl-visual-order`). Text controls keep the keys for their
/// caret. Returns whether focus moved.
fn focusgroup_key_action(page: &Rc<PageDom>, target: NodeId, key: &str) -> bool {
    use pyro_dom::focus_group::FocusgroupMove;
    if !matches!(key, "ArrowUp" | "ArrowDown" | "ArrowLeft" | "ArrowRight" | "Home" | "End") {
        return false;
    }
    let next = {
        let layout = page.layout();
        let dom = page.dom.borrow();
        if is_directional_input_handler(&dom, target) {
            return false;
        }
        if dom.focusgroup_owner_of(target).is_none() {
            return false;
        }
        let (writing_mode, direction) = {
            let style = layout.style();
            (
                style.computed_value(&dom, target, "writing-mode").unwrap_or_default(),
                style.computed_value(&dom, target, "direction").unwrap_or_default(),
            )
        };
        let vertical = writing_mode.starts_with("vertical") || writing_mode.starts_with("sideways");
        let rtl = direction == "rtl";
        // A focused scroll container keeps the arrows of the axes it scrolls in (Chrome's focusgroup
        // treats it as a directional input handler there): overflow-x the left and right keys,
        // overflow-y the up and down ones.
        let scrolls = |property: &str| {
            matches!(layout.style().computed_value(&dom, target, property).as_deref(), Some("scroll" | "auto"))
        };
        if (matches!(key, "ArrowLeft" | "ArrowRight") && scrolls("overflow-x"))
            || (matches!(key, "ArrowUp" | "ArrowDown") && scrolls("overflow-y"))
        {
            return false;
        }
        // (inline axis, forward) for each physical arrow.
        let (inline, forward) = match (key, vertical) {
            ("ArrowLeft" | "ArrowRight", false) => (true, (key == "ArrowRight") != rtl),
            ("ArrowUp" | "ArrowDown", false) => (false, key == "ArrowDown"),
            ("ArrowUp" | "ArrowDown", true) => (true, (key == "ArrowDown") != (rtl != (writing_mode == "sideways-lr"))),
            ("ArrowLeft" | "ArrowRight", true) => {
                let lr = matches!(writing_mode.as_str(), "vertical-lr" | "sideways-lr");
                (false, (key == "ArrowRight") == lr)
            }
            _ => (false, false),
        };
        let mv = match key {
            "Home" => FocusgroupMove::First,
            "End" => FocusgroupMove::Last,
            _ if forward => FocusgroupMove::Next { inline },
            _ => FocusgroupMove::Previous { inline },
        };
        dom.focusgroup_move_target(target, mv, &|n| is_focusable_area(&layout, &dom, n), Some(&layout))
    };
    match next {
        Some(n) => {
            focus_element(page, n);
            true
        }
        None => false,
    }
}

fn is_menu_item(dom: &Dom, id: NodeId) -> bool {
    matches!(local(dom, id).as_deref(), Some("menuitem" | "menuitemcheckbox" | "menuitemradio"))
}

fn owning_menu_container(dom: &Dom, item: NodeId) -> Option<(NodeId, bool)> {
    let mut cur = dom.parent_element(item).ok().flatten();
    while let Some(n) = cur {
        match local(dom, n).as_deref() {
            Some("menubar") => return Some((n, true)),
            Some("menulist") => return Some((n, false)),
            Some("submenu" | "fieldset") => cur = dom.parent_element(n).ok().flatten(),
            _ => return None,
        }
    }
    None
}

fn submenu_menulist_of(dom: &Dom, item: NodeId) -> Option<NodeId> {
    if local(dom, item).as_deref() != Some("menuitem") {
        return None;
    }
    let submenu = dom.parent_element(item).ok().flatten().filter(|&p| local(dom, p).as_deref() == Some("submenu"))?;
    dom.children(submenu).ok()?.find(|&c| local(dom, c).as_deref() == Some("menulist"))
}

fn menu_items_in(dom: &Dom, layout: &pyro_dom::layout::Layout, container: NodeId) -> Vec<NodeId> {
    let mut items = Vec::new();
    let mut stack = dom
        .children(container)
        .map(|c| {
            let mut v: Vec<_> = c.collect();
            v.reverse();
            v
        })
        .unwrap_or_default();
    while let Some(n) = stack.pop() {
        if is_menu_item(dom, n) {
            if !dom.is_disabled(n).unwrap_or(true)
                && dom.is_focusable(n).unwrap_or(false)
                && layout.computed_style_value(dom, n, "display") != "none"
            {
                items.push(n);
            }
            continue;
        }
        if matches!(local(dom, n).as_deref(), Some("menulist" | "menubar")) {
            continue;
        }
        if let Ok(ch) = dom.children(n) {
            let v: Vec<_> = ch.collect();
            for c in v.into_iter().rev() {
                stack.push(c);
            }
        }
    }
    items
}

fn ancestor_menubar_chain(dom: &Dom, mut menulist: NodeId) -> Option<(NodeId, NodeId, NodeId)> {
    // Returns (menubar, top_menubar_item, outermost_menulist)
    let mut outermost = menulist;
    for _ in 0..32 {
        let Some(invoker) = dom.popover_invoker(menulist).or_else(|| {
            dom.parent_element(menulist)
                .ok()
                .flatten()
                .filter(|&p| local(dom, p).as_deref() == Some("submenu"))
                .and_then(|s| dom.children(s).ok().and_then(|mut ch| ch.find(|&c| local(dom, c).as_deref() == Some("menuitem"))))
        }) else {
            return None;
        };
        let Some((container, is_menubar)) = owning_menu_container(dom, invoker) else {
            return None;
        };
        if is_menubar {
            return Some((container, invoker, outermost));
        }
        menulist = container;
        outermost = container;
    }
    None
}

fn menu_key_action(page: &Rc<PageDom>, target: NodeId, key: &str) -> bool {
    if !matches!(key, "ArrowUp" | "ArrowDown" | "ArrowLeft" | "ArrowRight" | "Home" | "End" | "PageUp" | "PageDown") {
        return false;
    }
    enum MenuAction {
        Focus(NodeId),
        OpenSubmenu { menulist: NodeId, invoker: NodeId, focus_last: bool },
        CloseSubmenu { menulist: NodeId, return_to: NodeId },
        StepMenubar { close_menulist: Option<NodeId>, next_item: NodeId, open_submenu: Option<NodeId> },
    }
    let action = {
        let layout = page.layout();
        let dom = page.dom.borrow();
        if !is_menu_item(&dom, target) {
            return false;
        }
        let Some((container, is_menubar)) = owning_menu_container(&dom, target) else {
            return false;
        };
        if dom.is_menu_tree_violating(container) {
            return false;
        }
        let items = menu_items_in(&dom, &layout, container);
        let pos = items.iter().position(|&n| n == target);
        if is_menubar {
            match key {
                "ArrowRight" | "ArrowLeft" => {
                    let Some(at) = pos else { return false };
                    if items.len() <= 1 {
                        return true;
                    }
                    let next_idx = if key == "ArrowRight" { (at + 1) % items.len() } else { (at + items.len() - 1) % items.len() };
                    let next_item = items[next_idx];
                    let current_open = submenu_menulist_of(&dom, target).filter(|&m| dom.is_popover_showing(m));
                    let open_submenu = current_open.and_then(|_| submenu_menulist_of(&dom, next_item));
                    Some(MenuAction::StepMenubar { close_menulist: current_open, next_item, open_submenu })
                }
                "ArrowDown" | "ArrowUp" => {
                    submenu_menulist_of(&dom, target).map(|menulist| MenuAction::OpenSubmenu {
                        menulist,
                        invoker: target,
                        focus_last: key == "ArrowUp",
                    })
                }
                "Home" | "End" => {
                    let edge = if key == "Home" { items.first() } else { items.last() }.copied();
                    edge.filter(|&n| n != target).map(MenuAction::Focus)
                }
                _ => None,
            }
        } else {
            match key {
                "ArrowDown" | "ArrowUp" => {
                    let Some(at) = pos else { return false };
                    if items.is_empty() {
                        return true;
                    }
                    let next_idx = if key == "ArrowDown" { (at + 1) % items.len() } else { (at + items.len() - 1) % items.len() };
                    Some(MenuAction::Focus(items[next_idx]))
                }
                "Home" | "End" => {
                    let edge = if key == "Home" { items.first() } else { items.last() }.copied();
                    edge.filter(|&n| n != target).map(MenuAction::Focus)
                }
                "PageDown" | "PageUp" => {
                    let Some(at) = pos else { return false };
                    let last = items.len().saturating_sub(1);
                    let list_rect = layout.bounding_client_rect(&dom, container);
                    let visible: Vec<usize> = items
                        .iter()
                        .enumerate()
                        .filter(|&(_, &o)| {
                            let r = layout.bounding_client_rect(&dom, o);
                            let mid = r.y + r.height / 2.0;
                            r.height > 0.0 && mid >= list_rect.y && mid <= list_rect.y + list_rect.height
                        })
                        .map(|(i, _)| i)
                        .collect();
                    let (first_visible, last_visible) = match (visible.first(), visible.last()) {
                        (Some(&f), Some(&l)) => (f, l),
                        _ => (0, last),
                    };
                    let page_len = (last_visible - first_visible).max(1);
                    let next_idx = if key == "PageDown" {
                        if at < last_visible { last_visible } else { (at + page_len).min(last) }
                    } else if at > first_visible {
                        first_visible
                    } else {
                        at.saturating_sub(page_len)
                    };
                    (next_idx != at).then_some(MenuAction::Focus(items[next_idx]))
                }
                "ArrowRight" => {
                    if let Some(sub) = submenu_menulist_of(&dom, target) {
                        Some(MenuAction::OpenSubmenu { menulist: sub, invoker: target, focus_last: false })
                    } else if let Some((menubar, mb_item, outermost)) = ancestor_menubar_chain(&dom, container) {
                        let mb_items = menu_items_in(&dom, &layout, menubar);
                        let Some(at) = mb_items.iter().position(|&n| n == mb_item) else { return true };
                        if mb_items.len() <= 1 {
                            return true;
                        }
                        let next_item = mb_items[(at + 1) % mb_items.len()];
                        let open_submenu = submenu_menulist_of(&dom, next_item);
                        Some(MenuAction::StepMenubar { close_menulist: Some(outermost), next_item, open_submenu })
                    } else {
                        return true;
                    }
                }
                "ArrowLeft" => {
                    let invoker_in_menulist = dom.popover_invoker(container).and_then(|inv| {
                        owning_menu_container(&dom, inv).filter(|&(_, is_mb)| !is_mb).map(|_| inv)
                    });
                    if let Some(inv) = invoker_in_menulist {
                        Some(MenuAction::CloseSubmenu { menulist: container, return_to: inv })
                    } else if let Some((menubar, mb_item, outermost)) = ancestor_menubar_chain(&dom, container) {
                        let mb_items = menu_items_in(&dom, &layout, menubar);
                        let Some(at) = mb_items.iter().position(|&n| n == mb_item) else { return true };
                        if mb_items.len() <= 1 {
                            return true;
                        }
                        let prev_item = mb_items[(at + mb_items.len() - 1) % mb_items.len()];
                        let open_submenu = submenu_menulist_of(&dom, prev_item);
                        Some(MenuAction::StepMenubar { close_menulist: Some(outermost), next_item: prev_item, open_submenu })
                    } else {
                        return true;
                    }
                }
                _ => None,
            }
        }
    };
    let Some(action) = action else { return false };
    match action {
        MenuAction::Focus(n) => focus_element(page, n),
        MenuAction::OpenSubmenu { menulist, invoker, focus_last } => {
            if !page.dom.borrow().is_popover_showing(menulist)
                && crate::popover::check_popover_validity(page, menulist, false, false).unwrap_or(false)
            {
                let _ = crate::popover::show_popover(page, menulist, false, Some(invoker));
            }
            crate::popover::focus_menulist_edge_item(page, menulist, true, true, focus_last);
        }
        MenuAction::CloseSubmenu { menulist, return_to } => {
            let _ = crate::popover::hide_popover(page, menulist, true, true, false, None);
            focus_element(page, return_to);
        }
        MenuAction::StepMenubar { close_menulist, next_item, open_submenu } => {
            if let Some(m) = close_menulist {
                let _ = crate::popover::hide_popover(page, m, false, true, false, None);
            }
            focus_element(page, next_item);
            if let Some(sub) = open_submenu {
                if !page.dom.borrow().is_popover_showing(sub)
                    && crate::popover::check_popover_validity(page, sub, false, false).unwrap_or(false)
                {
                    let _ = crate::popover::show_popover(page, sub, false, Some(next_item));
                }
            }
        }
    }
    true
}

fn ancestor_menu_item(dom: &Dom, id: NodeId) -> Option<NodeId> {
    let mut cur = Some(id);
    while let Some(n) = cur {
        if is_menu_item(dom, n) {
            return Some(n);
        }
        cur = dom.parent_element(n).ok().flatten();
    }
    None
}

thread_local! {
    static MENU_OPENED_ON_DOWN: std::cell::Cell<Option<NodeId>> = const { std::cell::Cell::new(None) };
}

fn take_menu_opened_on_down(el: NodeId) -> bool {
    MENU_OPENED_ON_DOWN.with(|c| {
        if c.get() == Some(el) {
            c.set(None);
            true
        } else {
            false
        }
    })
}

fn clear_menu_opened_on_down() {
    MENU_OPENED_ON_DOWN.with(|c| c.set(None));
}

fn menu_open_on_press(page: &Rc<PageDom>, target: NodeId) {
    clear_menu_opened_on_down();
    let open = {
        let dom = page.dom.borrow();
        let Some(item) = ancestor_menu_item(&dom, target) else { return };
        if dom.is_disabled(item).unwrap_or(false) {
            return;
        }
        submenu_menulist_of(&dom, item).map(|m| (item, m, dom.is_popover_showing(m)))
    };
    if let Some((item, menulist, false)) = open {
        if crate::popover::check_popover_validity(page, menulist, false, false).unwrap_or(false) {
            let _ = crate::popover::show_popover(page, menulist, false, Some(item));
            if page.dom.borrow().is_popover_showing(menulist) {
                MENU_OPENED_ON_DOWN.with(|c| c.set(Some(item)));
            }
        }
    }
}

fn menu_drag_move(page: &Rc<PageDom>, target: NodeId) {
    let pressed = page.button_press_target(MouseButton::Left);
    let action = {
        let dom = page.dom.borrow();
        let Some(p) = pressed.and_then(|n| ancestor_menu_item(&dom, n)) else { return };
        let Some(cur_item) = ancestor_menu_item(&dom, target) else { return };
        if p == cur_item || dom.is_disabled(cur_item).unwrap_or(true) {
            return;
        }
        let sub = submenu_menulist_of(&dom, cur_item);
        let close_menubar_sub = owning_menu_container(&dom, cur_item)
            .filter(|&(_, is_mb)| is_mb)
            .and_then(|(mb, _)| {
                dom.children(mb).ok()?.find_map(|c| {
                    if local(&dom, c).as_deref() == Some("submenu") {
                        dom.children(c).ok()?.find(|&m| {
                            local(&dom, m).as_deref() == Some("menulist")
                                && dom.is_popover_showing(m)
                                && Some(m) != sub
                        })
                    } else {
                        None
                    }
                })
            });
        Some((cur_item, sub, close_menubar_sub))
    };
    let Some((cur_item, sub, close_menubar_sub)) = action else { return };
    if let Some(m) = close_menubar_sub {
        let _ = crate::popover::hide_popover(page, m, false, true, false, None);
    }
    if let Some(menulist) = sub {
        if !page.dom.borrow().is_popover_showing(menulist)
            && crate::popover::check_popover_validity(page, menulist, false, false).unwrap_or(false)
        {
            let _ = crate::popover::show_popover(page, menulist, false, Some(cur_item));
            if page.dom.borrow().is_popover_showing(menulist) {
                MENU_OPENED_ON_DOWN.with(|c| c.set(Some(cur_item)));
            }
        }
    }
}

fn menu_drag_pick_target(dom: &Dom, pressed: Option<NodeId>, target: NodeId) -> Option<NodeId> {
    let p_item = ancestor_menu_item(dom, pressed?)?;
    let r_item = ancestor_menu_item(dom, target)?;
    (p_item != r_item && !dom.is_disabled(r_item).unwrap_or(true)).then_some(r_item)
}

fn menu_typeahead(page: &Rc<PageDom>, item: NodeId, text: &str) -> bool {
    let container = {
        let dom = page.dom.borrow();
        if !is_menu_item(&dom, item) {
            return false;
        }
        let Some((c, _)) = owning_menu_container(&dom, item) else { return false };
        if dom.is_menu_tree_violating(c) {
            return false;
        }
        c
    };
    let typed = text.to_lowercase();
    if typed.trim().is_empty() {
        return true;
    }
    let now = crate::event::page_now_ms(page);
    let search = {
        let mut state = page.option_typeahead.borrow_mut();
        if state.0 != Some(container) || now - state.2 > 1000.0 {
            state.0 = Some(container);
            state.1.clear();
        }
        state.1.push_str(&typed);
        state.2 = now;
        state.1.clone()
    };
    let first = search.chars().next().unwrap_or(' ');
    let needle = if search.chars().all(|c| c == first) { first.to_string() } else { search };
    let found = {
        let dom = page.dom.borrow();
        let layout = page.layout();
        let items = menu_items_in(&dom, &layout, container);
        let start = items.iter().position(|&o| o == item).map_or(0, |p| p + 1);
        (0..items.len())
            .map(|k| items[(start + k) % items.len()])
            .find(|&o| {
                dom.text_content(o)
                    .ok()
                    .flatten()
                    .is_some_and(|t| t.trim().to_lowercase().starts_with(&needle))
            })
    };
    if let Some(next) = found {
        focus_element(page, next);
    }
    true
}

/// The value-changing keys of form controls (Chrome's default handlers):
/// ArrowUp/ArrowDown step a number input; arrows, PageUp/PageDown, Home and
/// End move a range slider; arrows move the checked radio button (and
/// focus) within its group; arrows, Home and End change a single-selection
/// `<select>`'s option. A change fires `input` and `change`. Returns
/// whether the key was such an action (handled, even when nothing changed).
fn control_key_action(page: &Rc<PageDom>, el: NodeId, key: &str) -> bool {
    let (name, ty, mutable) = {
        let dom = page.dom.borrow();
        let Some(name) = local(&dom, el) else { return false };
        if !matches!(name.as_str(), "input" | "select") {
            return false;
        }
        let ty = dom.input_type(el).ok();
        // `readonly` does not apply to a select.
        let readonly = name == "input" && dom.has_attribute(el, "readonly").unwrap_or(false);
        let mutable = !dom.is_disabled(el).unwrap_or(true) && !readonly;
        (name, ty, mutable)
    };
    let changed = match (name.as_str(), ty) {
        ("input", Some(InputType::Number)) => {
            let up = match key {
                "ArrowUp" => true,
                "ArrowDown" => false,
                _ => return false,
            };
            // Canceled (or the document went away in the listener): nothing steps, no `input`/`change`.
            if !mutable {
                false
            } else {
                match number_step(page, el, up) {
                    Some(changed) => changed,
                    None => return true,
                }
            }
        }
        ("input", Some(InputType::Range)) => {
            if !matches!(
                key,
                "ArrowUp" | "ArrowRight" | "ArrowDown" | "ArrowLeft" | "PageUp" | "PageDown" | "Home" | "End"
            ) {
                return false;
            }
            mutable && step_by_key(page, el, |dom| range_key(dom, el, key))
        }
        ("input", Some(InputType::Radio)) => {
            let forward = match key {
                "ArrowDown" | "ArrowRight" => true,
                "ArrowUp" | "ArrowLeft" => false,
                _ => return false,
            };
            let next = next_radio(&page.dom.borrow(), el, forward);
            if let Some(next) = next {
                focus_element(page, next);
                keyboard_click(page, next);
            }
            // The click fired the events.
            false
        }
        ("select", _) => {
            if !matches!(key, "ArrowUp" | "ArrowDown" | "ArrowLeft" | "ArrowRight" | "Home" | "End") {
                return false;
            }
            let mode = {
                let dom = page.dom.borrow();
                page.layout().computed_style_value(&dom, el, "writing-mode")
            };
            let step: i32 = match (key, mode.as_str()) {
                ("ArrowDown", _) => 1,
                ("ArrowUp", _) => -1,
                ("ArrowRight", "vertical-lr" | "sideways-lr") | ("ArrowLeft", "vertical-rl" | "sideways-rl") => 1,
                ("ArrowLeft", "vertical-lr" | "sideways-lr") | ("ArrowRight", "vertical-rl" | "sideways-rl") => -1,
                ("ArrowLeft" | "ArrowRight", _) => return false,
                ("End", _) => 2,
                ("Home", _) => -2,
                _ => return false,
            };
            mutable
                && select_by_key(page, el, |options, current| {
                    let pos = current.and_then(|c| options.iter().position(|&o| o == c));
                    match (step, pos) {
                        (1, Some(p)) => options.get(p + 1).copied(),
                        (-1, Some(p)) => p.checked_sub(1).map(|p| options[p]),
                        (1 | -2, _) => options.first().copied(),
                        _ => options.last().copied(),
                    }
                })
        }
        _ => return false,
    };
    if changed {
        fire_control_change(page, el);
    }
    true
}

/// A trusted left-button release (`mouseup` not canceled) on an option of a customizable select's
/// open picker, or inside one: as Chromium, the option is picked (the only selected option, by the
/// user) unless it is disabled, `input` and `change` fire when the selection changed, and the
/// picker closes with the select focused.
fn select_picker_option_release(page: &Rc<PageDom>, target: NodeId, skip_select: Option<NodeId>) {
    let (select, option, index, multiple) = {
        let dom = page.dom.borrow();
        if !dom.has_select_elements() {
            return;
        }
        let mut cur = Some(target);
        let mut option = None;
        while let Some(n) = cur {
            match local(&dom, n).as_deref() {
                Some("option") => {
                    option = Some(n);
                    break;
                }
                Some("select") => return,
                _ => {}
            }
            cur = dom.parent(n).ok().flatten();
        }
        let Some(option) = option else { return };
        let Some(select) = dom.option_nearest_select(option).ok().flatten() else { return };
        if Some(select) == skip_select || !dom.is_select_picker_open(select) || dom.is_disabled(option).unwrap_or(true) {
            return;
        }
        let Some(index) = dom.select_options(select).ok().and_then(|o| o.iter().position(|&x| x == option)) else {
            return;
        };
        let multiple = dom.has_attribute(select, "multiple").unwrap_or(false);
        (select, option, index, multiple)
    };
    let changed = {
        let mut dom = page.dom.borrow_mut();
        if multiple {
            let selected = dom.option_selected(option).unwrap_or(false);
            let _ = dom.set_option_selected(option, !selected);
            true
        } else {
            let before = dom.selected_index(select).ok();
            let _ = dom.set_selected_index(select, index as i32);
            dom.selected_index(select).ok() != before
        }
    };
    if !multiple {
        crate::popover::hide_select_picker(page, select, true);
    }
    if changed {
        fire_control_change(page, select);
    }
}

/// A trusted left-button `mousedown` (not canceled) on an option of a list box (a select with
/// `multiple` or a display size above 1), or inside one: as Chromium, the option becomes the only
/// selected option (selectedness set by the user, so dirty) unless it is disabled or the select
/// is; `input` and `change` fire when the selection changed.
fn listbox_option_mousedown(page: &Rc<PageDom>, target: NodeId, is_touch: bool) {
    let (select, option, index, multiple) = {
        let dom = page.dom.borrow();
        let mut cur = Some(target);
        let mut option = None;
        while let Some(n) = cur {
            match local(&dom, n).as_deref() {
                Some("option") => {
                    option = Some(n);
                    break;
                }
                Some("select") => return,
                _ => {}
            }
            cur = dom.parent(n).ok().flatten();
        }
        let Some(option) = option else { return };
        let Some(select) = dom.option_nearest_select(option).ok().flatten() else { return };
        let multiple = dom.has_attribute(select, "multiple").unwrap_or(false);
        let size = dom
            .get_attribute(select, "size")
            .ok()
            .flatten()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .filter(|&s| s > 0)
            .unwrap_or(if multiple { 4 } else { 1 });
        if size <= 1 {
            return;
        }
        if dom.is_disabled(select).unwrap_or(true) || dom.is_disabled(option).unwrap_or(true) {
            return;
        }
        let Some(index) = dom.select_options(select).ok().and_then(|o| o.iter().position(|&x| x == option)) else {
            return;
        };
        (select, option, index, multiple)
    };
    let changed = {
        let mut dom = page.dom.borrow_mut();
        if (is_touch || is_base_listbox(&page.layout(), &dom, select)) && multiple {
            let selected = dom.option_selected(option).unwrap_or(false);
            let _ = dom.set_option_selected(option, !selected);
            true
        } else {
            let before = dom.selected_options(select).unwrap_or_default();
            let _ = dom.set_selected_index(select, index as i32);
            dom.selected_options(select).unwrap_or_default() != before
        }
    };
    if changed {
        fire_control_change(page, select);
    }
}

/// The keys of a customizable select (`appearance: base-select`, Chromium's behaviour) on a
/// trusted keydown without Ctrl, Meta or Alt. Returns whether the key was handled (no keypress
/// or other default action follows).
/// - The select focused with its picker closed: Space and the arrows open the picker without
///   changing the value; Enter opens it except on a Mac platform, and never submits the form.
/// - An option of its open picker focused: the arrows of the select's block axis (Down/Up, and in
///   a vertical writing mode Right/Left or Left/Right as its lines go; Down/Up stay secondary
///   keys) move the focus to the next or previous option that is enabled and displayed, without
///   wrapping; Home/PageUp and End/PageDown to the first or last; Enter and Space pick the
///   focused option (`input` and `change` when the value changed), close the picker and focus
///   the select. Escape is the close request (`popover::close_request`).
fn select_picker_key(page: &Rc<PageDom>, target: NodeId, key: &str) -> bool {
    let (select, option) = {
        let dom = page.dom.borrow();
        match local(&dom, target).as_deref() {
            Some("select") => (target, None),
            Some("option") => match dom.option_nearest_select(target).ok().flatten() {
                Some(select) if dom.is_select_picker_open(select) => (select, Some(target)),
                _ => return false,
            },
            _ => return false,
        }
    };
    let open = page.dom.borrow().is_select_picker_open(select);
    // The select itself focused while its picker is open: the keys act as on its selected option.
    let option = option.or_else(|| {
        let dom = page.dom.borrow();
        open.then(|| dom.selected_options(select).ok().and_then(|o| o.first().copied())).flatten()
    });
    let Some(option) = option else {
        if open || !crate::popover::has_select_picker(page, select) {
            return false;
        }
        match key {
            " " | "ArrowUp" | "ArrowDown" | "ArrowLeft" | "ArrowRight" => {
                crate::popover::show_select_picker(page, select)
            }
            "Enter" => {
                if !crate::window::platform(page).starts_with("Mac") {
                    crate::popover::show_select_picker(page, select);
                }
            }
            _ => return false,
        }
        return true;
    };
    match key {
        "Enter" | " " => {
            let multiple = page.dom.borrow().has_attribute(select, "multiple").unwrap_or(false);
            let changed = {
                let mut dom = page.dom.borrow_mut();
                if multiple {
                    let selected = dom.option_selected(option).unwrap_or(false);
                    let _ = dom.set_option_selected(option, !selected);
                    true
                } else {
                    let before = dom.selected_index(select).ok();
                    let index = dom.select_options(select).ok().and_then(|o| o.iter().position(|&x| x == option));
                    if let Some(index) = index {
                        let _ = dom.set_selected_index(select, index as i32);
                    }
                    dom.selected_index(select).ok() != before
                }
            };
            if !multiple {
                crate::popover::hide_select_picker(page, select, true);
            }
            if changed {
                fire_control_change(page, select);
            }
            true
        }
        "ArrowUp" | "ArrowDown" | "ArrowLeft" | "ArrowRight" | "Home" | "End" | "PageUp" | "PageDown" => {
            move_option_focus(page, select, option, key);
            true
        }
        _ => false,
    }
}

/// The arrow, Home, End, PageUp and PageDown keys on the focused `option` of `select` (an open
/// picker or a base-appearance listbox): focus moves to the next or previous option that is enabled
/// and displayed, without wrapping, along the select's block axis (Down/Up, and in a vertical writing
/// mode Right/Left or Left/Right as its lines go; the other arrow keys do nothing); Home and End go to
/// the first or last, PageDown to the last option in view (the next page when it is the focused
/// one), PageUp to the first (the previous page). The selection does not change.
fn move_option_focus(page: &Rc<PageDom>, select: NodeId, option: NodeId, key: &str) {
    let mode = {
        let dom = page.dom.borrow();
        page.layout().computed_style_value(&dom, select, "writing-mode")
    };
    // +1: the next option, -1: the previous one, 2/-2: the last/first one, 3/-3: a page down/up.
    let step: i32 = match (key, mode.as_str()) {
        ("ArrowDown", _) => 1,
        ("ArrowUp", _) => -1,
        ("ArrowRight", "vertical-lr" | "sideways-lr") | ("ArrowLeft", "vertical-rl" | "sideways-rl") => 1,
        ("ArrowLeft", "vertical-lr" | "sideways-lr") | ("ArrowRight", "vertical-rl" | "sideways-rl") => -1,
        ("ArrowLeft" | "ArrowRight", _) => return,
        ("End", _) => 2,
        ("Home", _) => -2,
        ("PageDown", _) => 3,
        _ => -3,
    };
    let (candidates, visible): (Vec<NodeId>, Vec<usize>) = {
        let dom = page.dom.borrow();
        let layout = page.layout();
        let candidates: Vec<NodeId> = dom
            .select_options(select)
            .unwrap_or_default()
            .into_iter()
            .filter(|&o| {
                o == option
                    || (!dom.is_disabled(o).unwrap_or(true) && layout.computed_style_value(&dom, o, "display") != "none")
            })
            .collect();
        // The options in view of a listbox or open picker: those whose middle is inside the
        // container's box (`::picker(select)` when open, else the `<select>` box).
        let visible = if step.abs() == 3 {
            let sel = if dom.is_select_picker_open(select) {
                layout
                    .pseudo_client_rect(&dom, select, 3)
                    .unwrap_or_else(|| layout.bounding_client_rect(&dom, select))
            } else {
                layout.bounding_client_rect(&dom, select)
            };
            candidates
                .iter()
                .enumerate()
                .filter(|&(_, &o)| {
                    let r = layout.bounding_client_rect(&dom, o);
                    let mid = r.y + r.height / 2.0;
                    r.height > 0.0 && mid >= sel.y && mid <= sel.y + sel.height
                })
                .map(|(i, _)| i)
                .collect()
        } else {
            Vec::new()
        };
        (candidates, visible)
    };
    let Some(at) = candidates.iter().position(|&o| o == option) else { return };
    let last = candidates.len() - 1;
    let (first_visible, last_visible) = match (visible.first(), visible.last()) {
        (Some(&f), Some(&l)) => (f, l),
        _ => (0, last),
    };
    let page_len = (last_visible - first_visible).max(1);
    let next = match step {
        1 => (at < last).then(|| at + 1),
        -1 => at.checked_sub(1),
        2 => Some(last),
        -2 => Some(0),
        3 => Some(if at < last_visible { last_visible } else { (at + page_len).min(last) }),
        _ => Some(if at > first_visible { first_visible } else { at.saturating_sub(page_len) }),
    };
    if let Some(next) = next.filter(|&n| n != at) {
        crate::popover::focus_picker_option(page, candidates[next]);
    }
}

/// The keys of the focused option of a base-appearance listbox (`<select multiple>` or `size` above 1
/// with `appearance: base-select`; Chromium's customizable listbox): the arrow, Home, End, PageUp and
/// PageDown keys move the focus ([`move_option_focus`]); Space and Enter toggle the focused option's
/// selectedness (`input` and `change` follow), another option of a single-selection listbox losing it.
/// Returns whether the key was handled.
fn base_listbox_key(page: &Rc<PageDom>, option: NodeId, key: &str) -> bool {
    if local(&page.dom.borrow(), option).as_deref() != Some("option") {
        return false;
    }
    let select = {
        let layout = page.layout();
        let dom = page.dom.borrow();
        match option_base_listbox(&layout, &dom, option) {
            Some(select) => select,
            None => return false,
        }
    };
    match key {
        "Enter" | " " => {
            if page.dom.borrow().is_disabled(option).unwrap_or(true) || page.dom.borrow().is_disabled(select).unwrap_or(true) {
                return true;
            }
            let selected = page.dom.borrow().option_selected(option).unwrap_or(false);
            let _ = page.dom.borrow_mut().set_option_selected(option, !selected);
            fire_control_change(page, select);
            true
        }
        "ArrowUp" | "ArrowDown" | "ArrowLeft" | "ArrowRight" | "Home" | "End" | "PageUp" | "PageDown" => {
            move_option_focus(page, select, option, key);
            true
        }
        _ => false,
    }
}

/// Typeahead on the focused `option` of an open picker or a base-appearance listbox: typed keys
/// (kept for a second) move the focus, without selecting, to the next enabled, displayed option whose
/// label starts with them (the focused one first when more than one key was typed). Returns whether
/// `option` is such an option.
fn option_typeahead(page: &Rc<PageDom>, option: NodeId, text: &str) -> bool {
    let select = {
        let layout = page.layout();
        let dom = page.dom.borrow();
        if !dom.element(option).is_ok_and(|e| e.is_html() && &*e.name.local == "option") {
            return false;
        }
        match dom.option_nearest_select(option).ok().flatten() {
            Some(s) if dom.is_select_picker_open(s) || is_base_listbox(&layout, &dom, s) => s,
            _ => return false,
        }
    };
    let typed = text.to_lowercase();
    if typed.trim().is_empty() {
        return true;
    }
    let now = crate::event::page_now_ms(page);
    let search = {
        let mut state = page.option_typeahead.borrow_mut();
        if state.0 != Some(select) || now - state.2 > 1000.0 {
            state.0 = Some(select);
            state.1.clear();
        }
        state.1.push_str(&typed);
        state.2 = now;
        state.1.clone()
    };
    // The same key typed again cycles through the options starting with it.
    let first = search.chars().next().unwrap_or(' ');
    let repeated = search.chars().all(|c| c == first);
    let needle = if repeated { first.to_string() } else { search };
    let found = {
        let dom = page.dom.borrow();
        let layout = page.layout();
        let options: Vec<NodeId> = dom
            .select_options(select)
            .unwrap_or_default()
            .into_iter()
            .filter(|&o| {
                o == option
                    || (!dom.is_disabled(o).unwrap_or(true) && layout.computed_style_value(&dom, o, "display") != "none")
            })
            .collect();
        let at = options.iter().position(|&o| o == option).unwrap_or(0);
        let start = if needle.chars().count() == 1 { at + 1 } else { at };
        (0..options.len())
            .map(|k| options[(start + k) % options.len()])
            .find(|&o| dom.option_text(o).unwrap_or_default().to_lowercase().starts_with(&needle))
    };
    if let Some(found) = found.filter(|&f| f != option) {
        crate::popover::focus_picker_option(page, found);
    }
    true
}

/// `input` and `change` for a value the user committed at once (a key
/// stepped or picked it): blurring later fires no second `change`.
pub(crate) fn fire_control_change(page: &Rc<PageDom>, el: NodeId) {
    fire_input_event(page, el, "input", "", None, false);
    fire_user_change(page, el);
    if page.focus_values.borrow().contains_key(&el) {
        page.remember_focus_value(el);
    multifield_on_focus(page, el);
    }
}

/// A user step of a number input (arrow key, spin button): Chromium fires a cancelable
/// `beforeinput` (empty `inputType`) before it changes the value. `None` when a listener canceled
/// it or removed the document or element; else whether the value changed.
fn number_step(page: &Rc<PageDom>, el: NodeId, up: bool) -> Option<bool> {
    let doc = page.document();
    if !fire_input_event(page, el, "beforeinput", "", None, true)
        || !focus_document_is_live(page)
        || page.document() != doc
        || !live_rendered_element(page, doc, el)
    {
        return None;
    }
    Some(step_by_key(page, el, |dom| dom.step_value(el, 1.0, up)))
}

/// The width of a number input's spin button, from its right edge.
const SPIN_BUTTON_WIDTH: f64 = 15.0;

/// A left press (mousedown not canceled) on the spin button of an enabled, writable
/// `<input type=number>`: the upper half steps up, the lower half down, as the arrow keys do
/// (`beforeinput`, then `input` and `change`).
fn number_spin_press(page: &Rc<PageDom>, target: NodeId, m: &MouseInput) {
    let rect = {
        let dom = page.dom.borrow();
        let is_number = local(&dom, target).as_deref() == Some("input")
            && dom.input_type(target).ok() == Some(InputType::Number)
            && !dom.is_disabled(target).unwrap_or(true)
            && !dom.has_attribute(target, "readonly").unwrap_or(false);
        if !is_number {
            return;
        }
        page.layout().bounding_client_rect(&dom, target)
    };
    if m.x < rect.x + rect.width - SPIN_BUTTON_WIDTH || m.x >= rect.x + rect.width || m.y < rect.y || m.y >= rect.y + rect.height {
        return;
    }
    if number_step(page, target, m.y < rect.y + rect.height / 2.0) == Some(true) {
        fire_control_change(page, target);
    }
}

/// Runs a value change of `el` and tells whether its value changed.
fn step_by_key(page: &Rc<PageDom>, el: NodeId, f: impl FnOnce(&mut Dom) -> pyro_dom::DomResult<()>) -> bool {
    let mut dom = page.dom.borrow_mut();
    let before = dom.value(el).ok();
    let _ = f(&mut dom);
    dom.value(el).ok() != before
}

/// An enabled `<input type=range>`: `el` itself (pyro's slider has no inner parts to hit).
fn enabled_range(dom: &Dom, el: NodeId) -> bool {
    local(dom, el).as_deref() == Some("input")
        && dom.input_type(el).ok() == Some(InputType::Range)
        && !dom.is_disabled(el).unwrap_or(true)
}

/// Moves a range slider's value to the pointer (Chromium's slider: the fraction of the element's
/// extent along its inline axis, from the inline start, snapped to its step): x and the width in a
/// horizontal writing mode, y and the height in a vertical one; the start is the left or top edge,
/// the opposite one for `direction: rtl` (and for `sideways-lr`, whose inline axis runs bottom to
/// top). True when the value changed.
fn range_value_at(page: &Rc<PageDom>, el: NodeId, x: f64, y: f64) -> bool {
    let (rect, writing_mode, direction) = {
        let dom = page.dom.borrow();
        let layout = page.layout();
        let style = layout.style();
        (
            layout.bounding_client_rect(&dom, el),
            style.computed_value(&dom, el, "writing-mode").unwrap_or_default(),
            style.computed_value(&dom, el, "direction").unwrap_or_default(),
        )
    };
    let vertical = writing_mode.starts_with("vertical") || writing_mode.starts_with("sideways");
    let (pos, start, extent) = if vertical { (y, rect.y, rect.height) } else { (x, rect.x, rect.width) };
    if !(extent > 0.0) {
        return false;
    }
    let mut fraction = ((pos - start) / extent).clamp(0.0, 1.0);
    if (direction == "rtl") != (writing_mode == "sideways-lr") {
        fraction = 1.0 - fraction;
    }
    let mut dom = page.dom.borrow_mut();
    let attr = |dom: &Dom, name: &str| dom.get_attribute(el, name).ok().flatten().and_then(pyro_dom::forms::parse_float);
    let min = attr(&dom, "min").unwrap_or(0.0);
    let max = attr(&dom, "max").unwrap_or(100.0).max(min);
    let before = dom.value(el).ok();
    let _ = dom.set_value_as_number(el, min + fraction * (max - min));
    dom.value(el).ok() != before
}

/// A left press on an enabled range slider whose mousedown was not canceled: the thumb jumps to
/// the pointer (`input`) and follows it while the button is held (`range_drag_move`); the release
/// commits (`change` when the value moved since the press), as in Chromium.
fn range_press(page: &Rc<PageDom>, target: NodeId, m: &MouseInput) {
    if !enabled_range(&page.dom.borrow(), target) {
        return;
    }
    let start = page.dom.borrow().value(target).unwrap_or_default();
    *page.range_drag.borrow_mut() = Some((target, start));
    if range_value_at(page, target, m.x, m.y) {
        fire_simple(page, target, "input", true, false);
    }
}

fn range_drag_move(page: &Rc<PageDom>, m: &MouseInput) {
    let Some(el) = page.range_drag.borrow().as_ref().map(|(el, _)| *el) else { return };
    if !enabled_range(&page.dom.borrow(), el) {
        return;
    }
    if range_value_at(page, el, m.x, m.y) {
        fire_simple(page, el, "input", true, false);
    }
}

fn range_release(page: &Rc<PageDom>) {
    let Some((el, start)) = page.range_drag.borrow_mut().take() else { return };
    let now = page.dom.borrow().value(el).unwrap_or_default();
    if now != start && page.dom.borrow().is_connected(el).unwrap_or(false) {
        fire_simple(page, el, "change", true, false);
    }
}

/// Active interactive CSS `resize` handle drag.
#[derive(Clone, Copy)]
pub(crate) struct ResizeDrag {
    el: NodeId,
    start_x: f64,
    start_y: f64,
    start_w: f64,
    start_h: f64,
    can_h: bool,
    can_v: bool,
    rtl: bool,
    inv: [f64; 4],
    inset_w: f64,
    inset_h: f64,
}

fn parse_css_matrix_2d(transform: &str) -> [f64; 4] {
    let s = transform.trim();
    if let Some(inner) = s.strip_prefix("matrix(").and_then(|s| s.strip_suffix(')')) {
        let nums: Vec<f64> = inner.split(',').filter_map(|p| p.trim().parse::<f64>().ok()).collect();
        if nums.len() == 6 {
            return [nums[0], nums[1], nums[2], nums[3]];
        }
    }
    [1.0, 0.0, 0.0, 1.0]
}

fn invert_2x2(m: [f64; 4]) -> Option<[f64; 4]> {
    let [a, b, c, d] = m;
    let det = a * d - b * c;
    if det.abs() < 1e-6 {
        return None;
    }
    Some([d / det, -b / det, -c / det, a / det])
}

fn resize_drag_press(page: &Rc<PageDom>, target: NodeId, m: &MouseInput) {
    let dom = page.dom.borrow();
    if !dom.is_connected(target).unwrap_or(false) {
        return;
    }
    let layout = page.layout.borrow();
    let cs = |prop: &str| layout.computed_style_value(&dom, target, prop);
    let resize = cs("resize");
    let (can_h, can_v) = match resize.as_str() {
        "both" => (true, true),
        "horizontal" => (true, false),
        "vertical" => (false, true),
        "block" | "inline" => {
            let wm = cs("writing-mode");
            let vertical_wm = wm.starts_with("vertical") || wm.starts_with("sideways");
            if resize == "block" {
                if vertical_wm { (true, false) } else { (false, true) }
            } else if vertical_wm {
                (false, true)
            } else {
                (true, false)
            }
        }
        _ => return,
    };
    let is_textarea = local(&dom, target).as_deref() == Some("textarea");
    if !is_textarea {
        let ox = cs("overflow-x");
        let oy = cs("overflow-y");
        if ox == "visible" && oy == "visible" {
            return;
        }
    }
    let r = layout.bounding_client_rect(&dom, target);
    let w = layout.offset_width(&dom, target);
    let h = layout.offset_height(&dom, target);
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    let mat = parse_css_matrix_2d(&cs("transform"));
    let Some(inv) = invert_2x2(mat) else { return };
    let [a, mb, c, d] = mat;
    let min_x = 0.0_f64.min(a * w).min(c * h).min(a * w + c * h);
    let min_y = 0.0_f64.min(mb * w).min(d * h).min(mb * w + d * h);
    let origin_x = r.x - min_x;
    let origin_y = r.y - min_y;
    let vx = m.x - origin_x;
    let vy = m.y - origin_y;
    let lx = inv[0] * vx + inv[2] * vy;
    let ly = inv[1] * vx + inv[3] * vy;
    let rtl = cs("direction") == "rtl";
    const HANDLE: f64 = 16.0;
    let in_x = if rtl { lx >= -1.0 && lx <= HANDLE } else { lx >= w - HANDLE && lx <= w + 1.0 };
    let in_y = ly >= h - HANDLE && ly <= h + 1.0;
    if !in_x || !in_y {
        return;
    }
    let border_box = cs("box-sizing") == "border-box";
    let px = |prop: &str| cs(prop).trim_end_matches("px").parse::<f64>().unwrap_or(0.0);
    let (inset_w, inset_h) = if border_box {
        (0.0, 0.0)
    } else {
        (
            px("border-left-width") + px("border-right-width") + px("padding-left") + px("padding-right"),
            px("border-top-width") + px("border-bottom-width") + px("padding-top") + px("padding-bottom"),
        )
    };
    *page.resize_drag.borrow_mut() = Some(ResizeDrag {
        el: target,
        start_x: m.x,
        start_y: m.y,
        start_w: w,
        start_h: h,
        can_h,
        can_v,
        rtl,
        inv,
        inset_w,
        inset_h,
    });
}

fn set_inline_style_prop(page: &Rc<PageDom>, el: NodeId, prop: &str, value: &str) {
    let mut dom = page.dom.borrow_mut();
    let existing = dom.get_attribute(el, "style").ok().flatten().unwrap_or("").to_owned();
    let mut decls: Vec<String> = existing
        .split(';')
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .filter(|d| {
            d.split_once(':')
                .is_none_or(|(k, _)| !k.trim().eq_ignore_ascii_case(prop))
        })
        .map(ToOwned::to_owned)
        .collect();
    decls.push(format!("{prop}: {value}"));
    let _ = dom.set_attribute(el, "style", &decls.join("; "));
}

fn resize_drag_move(page: &Rc<PageDom>, m: &MouseInput) -> bool {
    let Some(drag) = *page.resize_drag.borrow() else { return false };
    if !page.dom.borrow().is_connected(drag.el).unwrap_or(false) {
        page.resize_drag.borrow_mut().take();
        return false;
    }
    let dvx = m.x - drag.start_x;
    let dvy = m.y - drag.start_y;
    let dlx = drag.inv[0] * dvx + drag.inv[2] * dvy;
    let dly = drag.inv[1] * dvx + drag.inv[3] * dvy;
    let dw = if drag.rtl { -dlx } else { dlx };
    let dh = dly;
    if drag.can_h {
        let cur_w = (drag.start_w - drag.inset_w).max(0.0);
        let new_w = (drag.start_w + dw - drag.inset_w).max(0.0);
        if (new_w - cur_w).abs() > f64::EPSILON {
            set_inline_style_prop(page, drag.el, "width", &format!("{new_w}px"));
        }
    }
    if drag.can_v {
        let cur_h = (drag.start_h - drag.inset_h).max(0.0);
        let new_h = (drag.start_h + dh - drag.inset_h).max(0.0);
        if (new_h - cur_h).abs() > f64::EPSILON {
            set_inline_style_prop(page, drag.el, "height", &format!("{new_h}px"));
        }
    }
    true
}

/// A range slider key: one step for an arrow, a tenth of the range (at
/// least a step) for PageUp/PageDown, the ends for Home/End.
fn range_key(dom: &mut Dom, el: NodeId, key: &str) -> pyro_dom::DomResult<()> {
    let attr =
        |dom: &Dom, name: &str| dom.get_attribute(el, name).ok().flatten().and_then(pyro_dom::forms::parse_float);
    let min = attr(dom, "min").unwrap_or(0.0);
    let max = attr(dom, "max").unwrap_or(100.0).max(min);
    match key {
        "Home" => dom.set_value_as_number(el, min),
        "End" => dom.set_value_as_number(el, max),
        "PageUp" | "PageDown" => {
            let step = dom
                .get_attribute(el, "step")
                .ok()
                .flatten()
                .and_then(pyro_dom::forms::parse_float)
                .filter(|&s| s > 0.0)
                .unwrap_or(1.0);
            let big = step.max((max - min) / 10.0);
            let v = dom.value_as_number(el)?;
            dom.set_value_as_number(el, if key == "PageUp" { v + big } else { v - big })
        }
        _ => {
            let up = matches!(key, "ArrowUp" | "ArrowRight");
            match dom.step_value(el, 1.0, up) {
                // step=any: a hundredth of the range.
                Err(_) => {
                    let v = dom.value_as_number(el)?;
                    let delta = (max - min) / 100.0;
                    dom.set_value_as_number(el, if up { v + delta } else { v - delta })
                }
                ok => ok,
            }
        }
    }
}

/// The enabled radio button after (or before) `el` in its group, wrapping.
fn next_radio(dom: &Dom, el: NodeId, forward: bool) -> Option<NodeId> {
    let name = dom.get_attribute(el, "name").ok().flatten().filter(|n| !n.is_empty())?.to_owned();
    let root = dom.root_node(el, false).ok()?;
    let form = dom.form_owner(el).ok().flatten();
    let group: Vec<NodeId> = dom
        .descendants(root)
        .ok()?
        .filter(|&n| {
            (n == el || !dom.is_disabled(n).unwrap_or(true))
                && local(dom, n).as_deref() == Some("input")
                && dom.input_type(n).ok() == Some(InputType::Radio)
                && dom.get_attribute(n, "name").ok().flatten() == Some(name.as_str())
                && dom.form_owner(n).ok().flatten() == form
        })
        .collect();
    let pos = group.iter().position(|&n| n == el)?;
    let next = if forward { (pos + 1) % group.len() } else { (pos + group.len() - 1) % group.len() };
    (group[next] != el).then_some(group[next])
}

/// Selects the option `pick` chooses among a select's enabled options,
/// given the selected one; tells whether the selection changed.
fn select_by_key(
    page: &Rc<PageDom>,
    select: NodeId,
    pick: impl FnOnce(&[NodeId], Option<NodeId>) -> Option<NodeId>,
) -> bool {
    let next = {
        let mut dom = page.dom.borrow_mut();
        let Ok(options) = dom.select_options(select) else { return false };
        let enabled: Vec<NodeId> = options.iter().copied().filter(|&o| !dom.is_disabled(o).unwrap_or(true)).collect();
        let current = dom.selected_options(select).ok().and_then(|s| s.first().copied());
        let current_enabled = current.filter(|c| enabled.contains(c));
        match pick(&enabled, current_enabled) {
            Some(next) if Some(next) != current => {
                let ok = match options.iter().position(|&o| o == next) {
                    Some(i) => dom.set_selected_index(select, i as i32).is_ok(),
                    None => dom.set_option_selected(next, true).is_ok(),
                };
                if !ok {
                    return false;
                }
                next
            }
            _ => return false,
        }
    };
    let scrolled = {
        let dom = page.dom.borrow();
        page.layout.borrow_mut().scroll_into_view_nearest_script_targets(
            &dom,
            next,
            pyro_dom::layout::ScrollAlign::Nearest,
            pyro_dom::layout::ScrollAlign::Nearest,
        )
    };
    queue_scroll_targets(page, scrolled);
    true
}

/// Typeahead in a focused single-selection `<select>`: the next enabled
/// option (after the selected one, wrapping) whose label starts with the
/// typed character. Returns whether `el` is such a select.
fn select_typeahead(page: &Rc<PageDom>, el: NodeId, text: &str) -> bool {
    if option_typeahead(page, el, text) {
        return true;
    }
    {
        let dom = page.dom.borrow();
        if local(&dom, el).as_deref() != Some("select") || dom.has_attribute(el, "multiple").unwrap_or(true) {
            return false;
        }
        if dom.is_disabled(el).unwrap_or(true) {
            return true;
        }
    }
    let prefix = text.to_lowercase();
    if prefix.trim().is_empty() {
        return true;
    }
    let labels: Vec<(NodeId, String)> = {
        let dom = page.dom.borrow();
        dom.select_options(el)
            .unwrap_or_default()
            .into_iter()
            .map(|o| (o, dom.option_text(o).unwrap_or_default().to_lowercase()))
            .collect()
    };
    let changed = select_by_key(page, el, |options, current| {
        let start = current.and_then(|c| options.iter().position(|&o| o == c)).map_or(0, |p| p + 1);
        (0..options.len())
            .map(|k| options[(start + k) % options.len()])
            .find(|o| labels.iter().any(|(id, label)| id == o && label.starts_with(&prefix)))
    });
    if changed {
        fire_control_change(page, el);
    }
    true
}

/// Text controls whose caret ArrowUp/ArrowDown move.
fn vertical_caret_control(dom: &Dom, el: NodeId) -> bool {
    match local(dom, el).as_deref() {
        Some("textarea") => true,
        Some("input") => matches!(
            dom.input_type(el),
            Ok(InputType::Text
                | InputType::Search
                | InputType::Tel
                | InputType::Url
                | InputType::Email
                | InputType::Password)
        ),
        _ => false,
    }
}

/// ArrowUp/ArrowDown caret movement as on macOS (the behaviour Playwright's
/// `moveUp`/`moveDown` editing commands name). A single-line input moves to its
/// start/end. A textarea moves by logical line (soft wrapping is not modelled),
/// keeping the UTF-16 column clamped to the target line, and moves to the
/// start/end from the first/last line. With a selection, Up starts from its
/// start and Down from its end; Shift extends. The preferred column is not kept
/// across successive moves.
fn move_caret_vertically(page: &Rc<PageDom>, el: NodeId, up: bool, extend: bool) {
    let multiline = local(&page.dom.borrow(), el).as_deref() == Some("textarea");
    let mut dom = page.dom.borrow_mut();
    let Ok((s, e)) = dom.selection(el) else { return };
    let (s, e) = (s as usize, e as usize);
    let Ok(v) = dom.value(el) else { return };
    let units: Vec<u16> = v.encode_utf16().collect();
    let len = units.len();
    let caret = if !multiline {
        if up {
            0
        } else {
            len
        }
    } else {
        let newline = u16::from(b'\n');
        let line_start = |pos: usize| units[..pos].iter().rposition(|&u| u == newline).map_or(0, |i| i + 1);
        let line_end = |pos: usize| units[pos..].iter().position(|&u| u == newline).map_or(len, |i| pos + i);
        let from = (if up { s } else { e }).min(len);
        let col = from - line_start(from);
        let target = if up {
            let start = line_start(from);
            if start == 0 {
                0
            } else {
                let prev = line_start(start - 1);
                prev + col.min(start - 1 - prev)
            }
        } else {
            let end = line_end(from);
            if end == len {
                len
            } else {
                let next = end + 1;
                next + col.min(line_end(next) - next)
            }
        };
        // Never split a surrogate pair.
        if target > 0 && target < len && (0xDC00..0xE000).contains(&units[target]) {
            target - 1
        } else {
            target
        }
    };
    let (ns, ne) = match (extend, up) {
        (false, _) => (caret, caret),
        (true, true) => (caret, e),
        (true, false) => (s, caret),
    };
    let _ = dom.set_selection_range(el, ns as u32, ne as u32);
    let scrolled = page.layout.borrow_mut().scroll_control_caret_into_view(&dom, el, caret as u32);
    drop(dom);
    if scrolled {
        crate::layout_api::fire_scroll(page, Some(el));
    }
    crate::editing::queue_control_selectionchange(page, el);
}

fn move_caret(page: &Rc<PageDom>, el: NodeId, key: &str, extend: bool) {
    let mut dom = page.dom.borrow_mut();
    let Ok((s, e)) = dom.selection(el) else { return };
    let len = dom.edit_value(el).map(|v| pyro_dom::dom::utf16_len(&v)).unwrap_or(0);
    let caret = match key {
        "ArrowLeft" => {
            if s != e && !extend {
                s
            } else {
                s.saturating_sub(1)
            }
        }
        "ArrowRight" => {
            if s != e && !extend {
                e
            } else {
                (e + 1).min(len)
            }
        }
        "Home" => 0,
        _ => len,
    };
    let (ns, ne) = if extend {
        match key {
            "ArrowLeft" | "Home" => (caret, e),
            _ => (s, caret),
        }
    } else {
        (caret, caret)
    };
    let _ = dom.set_selection_range(el, ns, ne);
    let scrolled = page.layout.borrow_mut().scroll_control_caret_into_view(&dom, el, caret);
    drop(dom);
    if scrolled {
        crate::layout_api::fire_scroll(page, Some(el));
    }
    crate::editing::queue_control_selectionchange(page, el);
}

fn delete(page: &Rc<PageDom>, el: NodeId, input_type: &str, backward: bool) {
    let doc = page.document();
    if !fire_input_event(page, el, "beforeinput", input_type, None, true)
        || page.document() != doc
        || !accepts_keyboard(page)
        || !live_rendered_element(page, doc, el)
    {
        return;
    }
    crate::edit_commands::record_control_edit(page, el, input_type);
    let changed = {
        let mut dom = page.dom.borrow_mut();
        if backward {
            dom.delete_backward(el).unwrap_or(false)
        } else {
            dom.delete_forward(el).unwrap_or(false)
        }
    };
    crate::edit_commands::note_control_edited(page, el);
    if changed {
        fire_input_event(page, el, "input", input_type, None, false);
        crate::combobox::on_text_input(page, el);
    } else if backward {
        crate::combobox::on_focus(page, el);
    }
}

fn enter_key(page: &Rc<PageDom>, target: NodeId) {
    let l = local(&page.dom.borrow(), target);
    match l.as_deref() {
        Some("textarea") => insert_text_at(page, target, "\n"),
        Some("input") => {
            let ty = page.dom.borrow().input_type(target).ok();
            // Enter activates a button input itself.
            if matches!(ty, Some(InputType::Submit | InputType::Image | InputType::Reset | InputType::Button)) {
                keyboard_click(page, target);
                return;
            }
            let action = implicit_submission(page, &page.dom.borrow(), target);
            match action {
                ImplicitSubmission::Click(b) => element_click(page, b),
                ImplicitSubmission::Submit(f) => submit_form(page, f, None, true),
                ImplicitSubmission::Nothing => {}
            }
        }
        // Enter on a link or a button: the user agent's simulated click is trusted, as `keyboard_click` makes it (HTML
        // "activation behavior"; Chrome `DispatchSimulatedClick(kFromUserAgent)`). Event Timing sees it only so, and it
        // takes the keydown's interaction id.
        Some("a" | "button" | "menuitem" | "menuitemcheckbox" | "menuitemradio") => {
            click_with_trust(page, target, true);
        }
        Some("summary" | "details") => keyboard_click(page, target),
        _ if svg_link_href(&page.dom.borrow(), target).is_some()
            || (page.dom.borrow().has_submit_behavior(target) && page.dom.borrow().is_form_associated(target)) =>
        {
            click_with_trust(page, target, true);
        }
        _ => {}
    }
}

enum ImplicitSubmission {
    Click(NodeId),
    Submit(NodeId),
    Nothing,
}

/// A field that blocks implicit submission (HTML §4.10.21.2): Enter in one
/// submits a form that has no submit button only when it is the only one.
fn blocks_implicit_submission(ty: InputType) -> bool {
    use InputType::*;
    matches!(ty, Text | Search | Tel | Url | Email | Password | Date | Month | Week | Time | DateTimeLocal | Number)
}

/// What Enter in the input `field` does, as in Chrome
/// (HTMLFormElement::SubmitImplicitly): the form's default button (its
/// first submit button, disabled or not) is clicked when enabled, and a
/// disabled one blocks submission; without one, a field that blocks
/// implicit submission submits the form when it is the only such field.
/// Other inputs (checkboxes, radios, ...) click the first enabled submit
/// button and never submit without one.
fn implicit_submission(page: &PageDom, dom: &Dom, field: NodeId) -> ImplicitSubmission {
    let Some(form) = dom.form_owner(field).ok().flatten() else { return ImplicitSubmission::Nothing };
    let Ok(controls) = dom.owned_form_elements(form) else { return ImplicitSubmission::Nothing };
    let trigger = dom.input_type(field).is_ok_and(blocks_implicit_submission);
    let mut blocking = 0;
    for n in controls {
        if is_submit_button(dom, n) {
            let disabled = dom.is_disabled(n).unwrap_or(false)
                || page.submit_behaviors.borrow().get(&n).is_some_and(|b| b.disabled.get());
            if !disabled {
                return ImplicitSubmission::Click(n);
            }
            if trigger {
                return ImplicitSubmission::Nothing;
            }
        } else if local(dom, n).as_deref() == Some("input") && dom.input_type(n).is_ok_and(blocks_implicit_submission) {
            blocking += 1;
        }
    }
    if trigger && blocking == 1 {
        ImplicitSubmission::Submit(form)
    } else {
        ImplicitSubmission::Nothing
    }
}

fn insert_text_at(page: &Rc<PageDom>, el: NodeId, text: &str) {
    if !is_text_control(&page.dom.borrow(), el) {
        return;
    }
    let input_type = if text == "\n" { "insertLineBreak" } else { "insertText" };
    let data = (text != "\n").then_some(text);
    let doc = page.document();
    match fire_input_event_outcome(page, el, "beforeinput", input_type, data, true) {
        InputEventOutcome::Canceled => return,
        InputEventOutcome::Allowed
            if page.document() != doc || !accepts_keyboard(page) || !live_rendered_element(page, doc, el) =>
        {
            return;
        }
        InputEventOutcome::Unheard | InputEventOutcome::Allowed => {}
    }
    match fire_text_input_outcome(page, el, text) {
        InputEventOutcome::Canceled => return,
        InputEventOutcome::Allowed
            if page.document() != doc || !accepts_keyboard(page) || !live_rendered_element(page, doc, el) =>
        {
            return;
        }
        InputEventOutcome::Unheard | InputEventOutcome::Allowed => {}
    }
    crate::edit_commands::record_control_edit(page, el, input_type);
    let changed = page.dom.borrow_mut().insert_text(el, text).unwrap_or(false);
    crate::edit_commands::note_control_edited(page, el);
    if changed {
        let scrolled = page.layout.borrow_mut().reveal_for_focus(&page.dom.borrow(), el);
        queue_scroll_targets(page, scrolled);
        crate::editing::queue_control_selectionchange(page, el);
        fire_input_event(page, el, "input", input_type, data, false);
        crate::combobox::on_text_input(page, el);
    }
}

/// CDP `Input.insertText`: inserts into the focused text control, or the live
/// remembered editing control after blur/window activation. Empty text deletes
/// the selection. Owner focus and document lifetime are checked after events.
pub fn insert_text(page: &Rc<PageDom>, text: &str) {
    if !accepts_keyboard(page) {
        return;
    }
    let target = page.dom.borrow().focused(page.document()).ok().flatten();
    if let Some(t) = target {
        if !text.is_empty() && crate::edit_context::handle_text_input(page, t, text) {
            return;
        }
    }
    if let Some(host) = target.and_then(|t| editing_host_of(page, t)) {
        if text.is_empty() {
            if crate::editing::selection_range(page).is_some_and(|(s, e)| s != e) {
                crate::editing::delete(page, host, true);
            }
        } else {
            crate::editing::insert_text(page, host, text);
        }
        return;
    }
    let Some(target) = target.or_else(|| remembered_editing_target(page)) else { return };
    if text.is_empty() {
        let has_selection = page.dom.borrow().selection(target).map(|(s, e)| s != e).unwrap_or(false);
        if has_selection {
            delete(page, target, "deleteContentBackward", true);
        }
        return;
    }
    insert_text_at(page, target, text);
}

/// Sequential focus navigation (Tab / Shift+Tab) from the focused element
/// through the flattened tabindex-ordered scopes of the document, its
/// shadow trees and slots (see `pyro_dom::focus_nav`), over focusable areas.
///
/// A focusgroup segment (a run of one owner's items with nothing else
/// between them in that order) is one tab stop: navigation passes over the
/// other items of the segment it leaves, and entering a segment lands on
/// its entry (`Dom::focusgroup_entry`) from either side.
fn focus_next(page: &Rc<PageDom>, _from: NodeId, backward: bool) {
    // Tab or Shift+Tab inside an open customizable select's picker closes it.
    let open_picker = {
        let dom = page.dom.borrow();
        let focused = dom.focused(page.document()).ok().flatten();
        focused.and_then(|f| match local(&dom, f).as_deref() {
            Some("select") => Some(f),
            Some("option") => dom.option_nearest_select(f).ok().flatten(),
            _ => None,
        })
    };
    if let Some(select) = open_picker.filter(|&s| page.dom.borrow().is_select_picker_open(s)) {
        crate::popover::hide_select_picker(page, select, false);
    }
    // Tab or Shift+Tab inside an open non-violating `<menulist>` closes it and steps from its invoker.
    let menu_tab_invoker = {
        let dom = page.dom.borrow();
        let focused = dom.focused(page.document()).ok().flatten();
        focused.and_then(|f| {
            let mut outermost = None;
            let mut cur = Some(f);
            while let Some(n) = cur {
                if local(&dom, n).as_deref() == Some("menulist") && dom.is_popover_showing(n) {
                    outermost = Some(n);
                }
                cur = dom.parent_element(n).ok().flatten();
            }
            let outer = outermost.filter(|&m| !dom.is_menu_tree_violating(m))?;
            Some((outer, dom.popover_invoker(outer)))
        })
    };
    if let Some((outer, _)) = menu_tab_invoker {
        crate::popover::dismiss_ancestor_menulists_with_focus(page, outer, false);
    }
    // Moving focus with Tab ends the `:active` state of a button or checkable input, or of the
    // label pressed for one, whose pointer is still down.
    {
        let doc = page.document();
        let dom = page.dom.borrow();
        let mut cur = dom.activated(doc);
        let mut clears = false;
        while let Some(n) = cur {
            if space_clickable(&dom, n) || (local(&dom, n).as_deref() == Some("label") && dom.labeled_control(n).ok().flatten().is_some_and(|c| space_clickable(&dom, c))) {
                clears = true;
                break;
            }
            cur = dom.parent(n).ok().flatten();
        }
        drop(dom);
        if clears {
            set_active(page, doc, None);
        }
    }
    let (current, start_point, start_tabindex, skip_backward_focused) = {
        let dom = page.dom.borrow();
        let doc = page.document();
        // HTML "sequential focus navigation starting point": with nothing focused, the node a
        // text directive scrolled to (still in the document) or live removal boundary point is
        // where the Tab starts from; when `start` is a descendant of `focused`, Tab starts from
        // `start` rather than `focused`.
        let start = page.sequential_start.take().filter(|&n| dom.is_connected(n).unwrap_or(false));
        let start_point = page
            .sequential_start_range
            .borrow_mut()
            .take()
            .map(|r| r.start())
            .filter(|&(c, _)| dom.is_connected(c).unwrap_or(false));
        let start_tabindex = page.sequential_start_tabindex.take().filter(|_| start.is_some() || start_point.is_some());
        let focused = dom.focused(doc).ok().flatten();
        if let Some((_, inv)) = menu_tab_invoker {
            (inv.or(focused).or(start), start_point, None, None)
        } else if let Some(f) = focused {
            if let Some(s) = start.filter(|&s| dom.shadow_including_contains(f, s)) {
                let f_tabindex = dom.tab_index(f).ok().filter(|&t| t > 0);
                (Some(s), None, f_tabindex, Some(f))
            } else {
                (Some(f), None, None, None)
            }
        } else if start.is_some() {
            (start, None, start_tabindex, None)
        } else {
            (None, start_point, start_tabindex, None)
        }
    };
    if !focus_next_from_with(page, current, start_point, start_tabindex, skip_backward_focused, backward) {
        // Past the last (or first) focusable area focus moves to the
        // browser's UI (the page keeps its focused element): a Space held
        // on the control no longer activates it, as when it blurs.
        if page.space_target.take().is_some() {
            let doc = page.document();
            let current = page.dom.borrow().focused(doc).ok().flatten();
            if current.is_some() && page.dom.borrow().activated(doc) == current {
                set_active(page, doc, None);
            }
        }
    }
}

/// Advances sequential focus navigation in `page` from `current`, descending into non-inert
/// child frames and exiting child frames back to their container when reaching the scope's end.
pub fn focus_next_from(page: &Rc<PageDom>, current: Option<NodeId>, backward: bool) -> bool {
    focus_next_from_with(page, current, None, None, None, backward)
}

fn focus_next_from_with(
    page: &Rc<PageDom>,
    current: Option<NodeId>,
    start_point: Option<(NodeId, u32)>,
    start_tabindex: Option<i32>,
    skip_backward_focused: Option<NodeId>,
    backward: bool,
) -> bool {
    let next = {
        let layout = page.layout();
        let dom = page.dom.borrow();
        let doc = page.document();
        let area = |n: NodeId| is_focusable_area(&layout, &dom, n) || default_summary_stop(&layout, &dom, n) || is_scroller_tab_stop(&layout, &dom, n);
        let step = |cur: Option<NodeId>| {
            dom.sequential_focus_target_with_tabindex(
                doc,
                cur,
                start_tabindex.filter(|_| cur == current),
                backward,
                &area,
                &layout,
            )
        };
        let start_col = page.sequential_start_column.take().filter(|&(n, _)| dom.is_connected(n).unwrap_or(false));
        let owner_of = |n: NodeId| {
            dom.focusgroup_owner_of(n).map(|(o, _)| o).or_else(|| {
                is_menu_item(&dom, n)
                    .then(|| {
                        owning_menu_container(&dom, n)
                            .filter(|&(c, is_mb)| is_mb && !dom.is_menu_tree_violating(c))
                            .map(|(c, _)| c)
                    })
                    .flatten()
            })
        };
        let leaving = current.and_then(owner_of);
        // Tab out of the end of a popover its invoker opened continues after the invoker, whose
        // focusgroup is one tab stop: the rest of that group's items are passed over too
        // (Shift+Tab back to the invoker lands on it, as it is entered from the popover).
        let popover_exit = if backward || leaving.is_some() {
            None
        } else {
            let mut cur = current;
            let mut owner = None;
            while let Some(n) = cur {
                if let Some(invoker) = dom.popover_invoker(n) {
                    owner = owner_of(invoker);
                    break;
                }
                cur = flat_parent_element(&dom, n);
            }
            owner
        };
        let passing = leaving.or(popover_exit);
        let mut next = if current.is_none() && !backward {
            if let Some((col_container, col_idx)) = start_col {
                let is_descendant = |node: NodeId| -> bool {
                    let mut cur = flat_parent_element(&dom, node);
                    while let Some(p) = cur {
                        if p == col_container {
                            return true;
                        }
                        cur = flat_parent_element(&dom, p);
                    }
                    false
                };
                let mut cand = step(Some(col_container));
                let mut guard = 0usize;
                while let Some(c) = cand {
                    if !is_descendant(c) || guard > 100_000 {
                        break;
                    }
                    if layout.node_starts_in_column(&dom, col_container, c).is_some_and(|col| col >= col_idx) {
                        break;
                    }
                    guard += 1;
                    cand = step(Some(c));
                }
                cand
            } else if let Some((container, offset)) = start_point {
                dom.sequential_focus_target_from_point_with_tabindex(doc, container, offset, start_tabindex, backward, &area, &layout)
            } else {
                step(current)
            }
        } else if current.is_none() {
            if let Some((container, offset)) = start_point {
                dom.sequential_focus_target_from_point_with_tabindex(doc, container, offset, start_tabindex, backward, &area, &layout)
            } else {
                step(current)
            }
        } else {
            let mut n = step(current);
            if backward && skip_backward_focused.is_some() && n == skip_backward_focused {
                n = step(n);
            }
            n
        };
        // Tab from an item that keeps the arrow keys goes to the adjacent
        // item of its focusgroup, the way out of it. An element past the
        // group (another focusgroup's item included) is reached as from any
        // item: entering another group lands on its entry.
        let handler = current.is_some_and(|c| is_directional_input_handler(&dom, c));
        let next_item = next.filter(|&n| handler && leaving.is_some() && owner_of(n) == leaving);
        if next_item.is_some() {
            next = None;
        }
        let mut guard = 0usize;
        // Pass over the rest of the segment being left.
        while let (Some(n), Some(o)) = (next, passing) {
            if owner_of(n) != Some(o) || guard > 100_000 {
                break;
            }
            guard += 1;
            next = step(Some(n));
        }
        match next {
            _ if next_item.is_some() => next_item,
            Some(n) => match owner_of(n) {
                Some(owner) => {
                    // The segment entered: `n` and the items of `owner`
                    // right after it in this direction.
                    let mut segment = vec![n];
                    let mut cur = n;
                    while let Some(m) = step(Some(cur)) {
                        if owner_of(m) != Some(owner) || segment.len() > 100_000 {
                            break;
                        }
                        segment.push(m);
                        cur = m;
                    }
                    if backward {
                        segment.reverse();
                    }
                    let memory = page.focusgroup_memory.borrow().get(&owner).copied();
                    let memory = memory.filter(|&m| dom.focusgroup_owner_of(m).is_some_and(|(o, f)| o == owner && f.memory));
                    let order = dom.focusgroup_items_in_order(owner, &area, Some(&layout));
                    dom.focusgroup_entry(&segment, &order, memory)
                }
                None => Some(n),
            },
            None => None,
        }
    };
    match next {
        Some(n) => {
            let is_owner = is_frame_owner(&page.dom.borrow(), n);
            if is_owner && page.hooks().is_some_and(|h| h.focus_child_frame(n, backward)) {
                return true;
            }
            // The stop on a default summary is no focusable area for `focus()`: Tab focuses the
            // details through the forced path, as the dialog focusing steps do.
            let (default_stop, carousel_stop) = {
                let layout = page.layout();
                let dom = page.dom.borrow();
                (
                    !is_focusable_area(&layout, &dom, n) && default_summary_stop(&layout, &dom, n),
                    is_carousel_tab_stop(&layout, &dom, n),
                )
            };
            if default_stop {
                crate::popover::focus_forced(page, n);
            } else {
                focus_element(page, n);
            }
            if carousel_stop {
                let doc = page.document();
                if page.dom.borrow().focused(doc).ok().flatten() == Some(n) {
                    let _ = page.dom.borrow_mut().set_marker_focus(doc, Some(true));
                }
            }
            true
        }
        None => page.hooks().is_some_and(|h| h.exit_frame_focus(backward)),
    }
}

/// The `<a>` or `<area>` with an `href` that is `el` or its nearest flat-tree ancestor.
fn closest_link(page: &PageDom, el: NodeId) -> Option<NodeId> {
    let dom = page.dom.borrow();
    let mut cur = Some(el);
    while let Some(n) = cur {
        let is_link = dom.element(n).is_ok_and(|e| e.is_html() && matches!(&*e.name.local, "a" | "area"));
        if is_link && dom.get_attribute(n, "href").ok().flatten().is_some() {
            return Some(n);
        }
        cur = flat_parent_element(&dom, n);
    }
    None
}

/// Tells the embedder a press went down on a link (speculation rules' `conservative` eagerness).
fn note_link_pointer_down(page: &PageDom, target: NodeId) {
    let Some(hooks) = page.hooks() else { return };
    if !hooks.wants_link_hover() {
        return;
    }
    if let Some(link) = closest_link(page, target) {
        hooks.link_pointer_down(link);
    }
}

/// The parent element in the flat tree: a slottable's slot, a shadow
/// root's host, else the parent element.
pub(crate) fn flat_parent_element(dom: &Dom, el: NodeId) -> Option<NodeId> {
    if let Some(slot) = dom.assigned_slot_any(el) {
        return Some(slot);
    }
    match dom.parent(el).ok().flatten() {
        Some(p) if dom.is_shadow_root(p).unwrap_or(false) => dom.fragment_host(p).ok().flatten(),
        // Unslotted light children of a shadow host have no flat-tree parent.
        Some(p) if dom.shadow_root(p).ok().flatten().is_some() => None,
        Some(p) if dom.element(p).is_ok() => Some(p),
        _ => None,
    }
}

// ----- mouse ----------------------------------------------------------------------

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum MouseKind {
    Pressed,
    Released,
    Moved,
    Wheel,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum MouseButton {
    #[default]
    None,
    Left,
    Middle,
    Right,
    Back,
    Forward,
}

impl MouseButton {
    /// The `MouseEvent.buttons` bit of this button.
    fn mask(self) -> u16 {
        match self {
            MouseButton::None => 0,
            MouseButton::Left => 1,
            MouseButton::Right => 2,
            MouseButton::Middle => 4,
            MouseButton::Back => 8,
            MouseButton::Forward => 16,
        }
    }

    fn dom_button(self) -> i16 {
        match self {
            MouseButton::Left | MouseButton::None => 0,
            MouseButton::Middle => 1,
            MouseButton::Right => 2,
            MouseButton::Back => 3,
            MouseButton::Forward => 4,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct MouseInput {
    pub x: f64,
    pub y: f64,
    pub button: MouseButton,
    pub buttons: u16,
    pub click_count: u32,
    pub modifiers: Modifiers,
    pub delta_x: f64,
    pub delta_y: f64,
    /// `movementX/Y` of a `pointermove`/`mousemove`: the move since the previous mouse input of
    /// the document. Set by the dispatcher, not by callers.
    pub movement: (f64, f64),
    /// A pen drives the pointer (`Input.dispatchMouseEvent` with `pointerType: "pen"`): its
    /// events are `pointerType` "pen" with its own `pointerId`. `None`: the mouse.
    pub pen: Option<PenState>,
}

/// A pen's state at one `Input.dispatchMouseEvent`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PenState {
    /// Degrees, -90 to 90.
    pub tilt_x: f64,
    pub tilt_y: f64,
    /// Degrees clockwise, 0 to 359.
    pub twist: f64,
    /// Normalized pressure while a button is down, 0 to 1.
    pub pressure: f64,
    /// -1 to 1.
    pub tangential_pressure: f64,
}

/// The `pointerId` of the pen (the mouse is 1; touches count up from 2 and skip this one, so no
/// touch pointer can share the pen's id: `setPointerCapture` and friends route by id).
pub const PEN_POINTER_ID: i32 = 1 << 30;

pub(crate) fn mouse_event(
    page: &Rc<PageDom>,
    iface: EventInterface,
    ty: &str,
    m: &MouseInput,
    cancelable: bool,
) -> EventData {
    let ev = EventCore::trusted(
        page,
        iface,
        ty,
        !matches!(ty, "mouseenter" | "mouseleave" | "pointerenter" | "pointerleave"),
        cancelable,
    );
    {
        let mut f = ev.fields.borrow_mut();
        f.client_x = m.x;
        f.client_y = m.y;
        f.screen_x = m.x;
        f.screen_y = m.y;
        // Chrome: a click, auxclick, dblclick or contextmenu has whole-number coordinates (the
        // frame's own space, truncated) though the pointer events before it kept their fractions
        // (WPT pointerevents/pointerevent_fractional_coordinates.html). Other mouse events stay.
        if matches!(ty, "click" | "auxclick" | "dblclick" | "contextmenu") {
            // Snapped to 1/64 px first (Chrome's layout unit): a point mapped back through a
            // frame's transform lands a rounding error below the whole pixel it came from.
            let whole = |v: f64| ((v * 64.0).round() / 64.0).floor();
            f.client_x = whole(f.client_x);
            f.client_y = whole(f.client_y);
            f.screen_x = whole(f.screen_x);
            f.screen_y = whole(f.screen_y);
        }
        // A physical mouse move or a boundary crossing changes no button.
        // MouseEvent uses 0 here; PointerEvent reserves -1 for this case.
        f.button = match ty {
            "pointermove" | "pointerrawupdate" | "pointerover" | "pointerout" | "pointerenter" | "pointerleave" => -1,
            "mousemove" | "mouseover" | "mouseout" | "mouseenter" | "mouseleave" | "dragover" => 0,
            _ => m.button.dom_button(),
        };
        f.buttons = m.buttons;
        if matches!(ty, "pointermove" | "pointerrawupdate" | "mousemove") {
            (f.movement_x, f.movement_y) = m.movement;
        }
        f.detail = m.click_count as f64;
        f.ctrl_key = m.modifiers.ctrl;
        f.shift_key = m.modifiers.shift;
        f.alt_key = m.modifiers.alt;
        f.meta_key = m.modifiers.meta;
        if iface == EventInterface::PointerEvent {
            f.pointer_id = 1;
            f.pointer_type = "mouse".into();
            f.is_primary = true;
            f.width = 1.0;
            f.height = 1.0;
            f.pressure = if m.buttons != 0 { 0.5 } else { 0.0 };
            if let Some(pen) = m.pen {
                f.pointer_id = PEN_POINTER_ID;
                f.pointer_type = "pen".into();
                f.pressure = if m.buttons != 0 { pen.pressure } else { 0.0 };
                f.tangential_pressure = pen.tangential_pressure;
                f.tilt_x = pen.tilt_x;
                f.tilt_y = pen.tilt_y;
                f.twist = pen.twist;
                let (altitude, azimuth) = crate::event::tilt_to_spherical(pen.tilt_x, pen.tilt_y);
                (f.altitude_angle, f.azimuth_angle) = (Some(altitude), azimuth);
            }
        }
        if iface == EventInterface::WheelEvent {
            f.delta_x = m.delta_x;
            f.delta_y = m.delta_y;
        }
    }
    ev
}

/// Fires the trusted mouse or pointer event `ty` at `target`; `false` when
/// it was canceled. An event nobody listens for (`crate::target::unheard`)
/// is not made: its dispatch would run nothing, and the default actions
/// around it are the caller's either way.
fn fire_mouse_outcome(
    page: &Rc<PageDom>,
    target: TargetKey,
    iface: EventInterface,
    ty: &str,
    m: &MouseInput,
    cancelable: bool,
    hit: Option<pyro_dom::geometry::GeneratedHit>,
) -> InputEventOutcome {
    if crate::target::unheard_input(page, ty, target, cancelable, None) {
        return InputEventOutcome::Unheard;
    }
    // A trusted mousedown, mouseup or dblclick is not dispatched at a disabled form control; at a
    // child of one it stops below the control.
    let mut stop = None;
    if iface == EventInterface::MouseEvent && matches!(ty, "mousedown" | "mouseup" | "dblclick") {
        let node = page.dom.borrow().key_node(target);
        if let Some(node) = node {
            if let Some(control) = disabled_control_of(page, node) {
                if control == node {
                    return InputEventOutcome::Allowed;
                }
                stop = key_of(page, control);
            }
        }
    }
    let ev = mouse_event(page, iface, ty, m, cancelable);
    ev.fields.borrow_mut().pseudo_hit = hit.map(|hit| (target, hit));
    if crate::target::fire_with(page, target, stop, &ev, &mut |_| {}) {
        InputEventOutcome::Allowed
    } else {
        InputEventOutcome::Canceled
    }
}

fn fire_mouse(
    page: &Rc<PageDom>,
    target: TargetKey,
    iface: EventInterface,
    ty: &str,
    m: &MouseInput,
    cancelable: bool,
    hit: Option<pyro_dom::geometry::GeneratedHit>,
) -> bool {
    fire_mouse_outcome(page, target, iface, ty, m, cancelable, hit) != InputEventOutcome::Canceled
}

/// Snapshot needed to emit compatibility mouse boundary events after `pointerrawupdate`
/// when pointer boundary events already ran before `pointerrawupdate`.
struct PendingMouseBoundary {
    prev_key: Option<TargetKey>,
    prev_connected: bool,
    left: Vec<NodeId>,
    tkey: TargetKey,
    entered: Vec<NodeId>,
}

fn dispatch_mouse_boundary(page: &Rc<PageDom>, m: &MouseInput, pm: &PendingMouseBoundary) {
    let connected = |n: NodeId| page.dom.borrow().is_connected(n).unwrap_or(false);
    let boundary = |ty: &str, at: TargetKey, cancelable: bool, related: Option<TargetKey>| {
        if crate::target::unheard_input(page, ty, at, cancelable, None) {
            return;
        }
        let ev = mouse_event(page, EventInterface::MouseEvent, ty, m, cancelable);
        ev.fields.borrow_mut().related_target = related;
        fire(page, at, &ev);
    };
    if let Some(p) = pm.prev_key.filter(|_| pm.prev_connected) {
        boundary("mouseout", p, true, Some(pm.tkey));
    }
    for &n in pm.left.iter().filter(|&&n| connected(n)) {
        if let Some(k) = key_of(page, n) {
            boundary("mouseleave", k, false, Some(pm.tkey));
        }
    }
    boundary("mouseover", pm.tkey, true, pm.prev_key);
    for &n in pm.entered.iter().rev().filter(|&&n| connected(n)) {
        if let Some(k) = key_of(page, n) {
            boundary("mouseenter", k, false, pm.prev_key);
        }
    }
}

/// The trusted `pointermove` of a mouse. `button` is `None` for a plain move (`button` -1) and
/// the changed button for a chorded press or release (Pointer Events: another button going down
/// or up while one stays down is a `pointermove` carrying that button, not a down or up).
fn fire_pointer_move(
    page: &Rc<PageDom>,
    target: TargetKey,
    m: &MouseInput,
    button: Option<i16>,
    hit: Option<pyro_dom::geometry::GeneratedHit>,
    locked: bool,
    mut pending_mouse: Option<PendingMouseBoundary>,
    skip_raw: bool,
) {
    let mut target = target;
    let mut hit = hit;
    let mut was_captured = page.mouse_capture.get().current.is_some();
    // `pointerrawupdate` (secure contexts only) comes first, unfiltered and not cancelable, and
    // is not held back by what the pointermove's listeners do.
    for (ty, cancelable) in [("pointerrawupdate", false), ("pointermove", true)] {
        if ty == "pointermove" {
            if let Some(pm) = pending_mouse.take() {
                dispatch_mouse_boundary(page, m, &pm);
            }
        }
        if crate::target::unheard(page, ty)
            || (ty == "pointerrawupdate" && (skip_raw || !crate::secure_context::secure_page(page)))
        {
            continue;
        }
        let ev = mouse_event(page, EventInterface::PointerEvent, ty, m, cancelable);
        {
            let mut f = ev.fields.borrow_mut();
            if let Some(b) = button {
                f.button = b;
            }
            f.pseudo_hit = hit.clone().map(|hit| (target, hit));
        }
        fire(page, target, &ev);
        if page.is_disposed() {
            return;
        }
        if ty == "pointerrawupdate" && !locked {
            if let Some(cap) = crate::pointer_capture::capture_target(page, m) {
                if let Some(k) = key_of(page, cap) {
                    target = k;
                    hit = None;
                }
            } else {
                let target_node = page.dom.borrow().key_node(target);
                let live = target_node.is_some_and(|n| {
                    page.dom.borrow().is_connected(n).unwrap_or(false)
                        && page.dom.borrow().node_document(n).ok() == Some(page.document())
                        && !hover_chain(page, n).is_empty()
                });
                if was_captured || !live {
                    let Some(new_node) = pointer_target(page, m.x, m.y, true) else { return };
                    let Some(new_key) = key_of(page, new_node) else { return };
                    let prev = page.hovered();
                    if prev != Some(new_node) || refresh_hover_trail(page) {
                        if let Some(next_pm) = dispatch_boundary_events_phase(page, prev, new_node, new_key, m, None, pending_mouse.is_none()) {
                            pending_mouse = Some(next_pm);
                        }
                    }
                    let new_live = page.dom.borrow().is_connected(new_node).unwrap_or(false)
                        && !hover_chain(page, new_node).is_empty();
                    if !new_live {
                        return;
                    }
                    target = new_key;
                    hit = None;
                }
            }
            was_captured = page.mouse_capture.get().current.is_some();
        }
    }
    if let Some(pm) = pending_mouse.take() {
        dispatch_mouse_boundary(page, m, &pm);
    }
}

/// The disabled form control `node` is, or is inside (a button, input, select or textarea, or a
/// form-associated custom element; not a fieldset, option or optgroup), the nearest one: Chromium
/// dispatches no trusted `mousedown`, `mouseup`, `click`, `auxclick` or `dblclick` at the control,
/// and for a child of it the event stops below the control (whatwg/html#5886), while the pointer
/// events and `mousemove` still fire (WPT html/semantics/disabled-elements).
fn disabled_control_of(page: &PageDom, node: NodeId) -> Option<NodeId> {
    let dom = page.dom.borrow();
    let mut cur = Some(node);
    while let Some(n) = cur {
        let control = dom
            .element(n)
            .is_ok_and(|e| !(e.is_html() && matches!(&*e.name.local, "fieldset" | "option" | "optgroup")));
        if control && dom.is_disabled(n).unwrap_or(false) {
            return Some(n);
        }
        cur = flat_parent_element(&dom, n);
    }
    None
}

/// The hit-test target at a viewport point. With `root_fallback`, empty
/// viewport space targets the root element, as Chrome hit-tests it; the
/// synthetic layout leaves such gaps (e.g. at Playwright's initial mouse
/// position, 0,0).
fn pointer_target(page: &PageDom, x: f64, y: f64, root_fallback: bool) -> Option<NodeId> {
    // While a view transition suppresses the document's rendering (its update callback is pending),
    // input targets the document element: what is on screen is not what the DOM lays out now.
    if page.view_transition_suppressed() {
        let doc = page.document();
        return page.dom.borrow().document_element(doc).ok().flatten();
    }
    let hit = crate::layout_api::hit_test(page, x, y);
    if hit.is_some() || !root_fallback {
        return hit;
    }
    let vp = page.viewport();
    if (0.0..vp.width as f64).contains(&x) && (0.0..vp.height as f64).contains(&y) {
        let doc = page.document();
        return page.dom.borrow().document_element(doc).ok().flatten();
    }
    None
}

/// Where the pointer last moved to (viewport coordinates), if it has.
pub fn pointer_position(page: &PageDom) -> Option<(f64, f64)> {
    page.pointer.borrow().as_ref().map(|m| (m.x, m.y))
}

/// The buttons held as of the last mouse input (`MouseEvent.buttons`), 0
/// before the pointer has moved.
pub fn pointer_buttons(page: &PageDom) -> u16 {
    page.pointer.borrow().as_ref().map_or(0, |m| m.buttons)
}

/// Records a press or release's `buttons` on the tracked pointer.
fn note_buttons(page: &PageDom, m: &MouseInput) {
    if let Some(p) = page.pointer.borrow_mut().as_mut() {
        p.buttons = m.buttons;
    }
}

/// Inclusive ancestors of `node` up to and including its document, innermost
/// first; empty when it is no longer in the page's document.
///
/// Along the flat tree (a shadow tree's elements go up through their host, a slotted one through
/// its slot), as Chrome's boundary events do: a shadow root receives none.
fn hover_chain(page: &PageDom, node: NodeId) -> Vec<NodeId> {
    let dom = page.dom.borrow();
    let mut chain = vec![node];
    let mut cur = node;
    while let Some(p) = flat_parent_element(&dom, cur) {
        chain.push(p);
        cur = p;
    }
    // The root element's parent is the document.
    if let Some(doc) = dom.parent(cur).ok().flatten() {
        chain.push(doc);
    }
    if chain.last() != Some(&page.document()) {
        chain.clear();
    }
    chain
}

/// What the page knows of the hovered node's ancestry, for boundary events after the node left
/// the document (Chrome's BoundaryEventDispatcher keeps the last known ancestor chain).
#[derive(Default)]
pub(crate) struct HoverTrail {
    /// The hovered node's ancestors (inclusive, innermost first, ending at the document) as they
    /// were when it became hovered; after a removal or unslotting, only those that survived it.
    chain: Vec<NodeId>,
    /// `Dom::removal_count` when the trail was last brought up to date.
    mark: u64,
    /// The hovered node's flat-tree ancestry broke since it became hovered (either `prev` itself
    /// was removed, or an ancestor/slot assignment changed).
    removed: bool,
    /// The hovered node itself was removed from the document (or re-inserted): it hears no out or
    /// leave, unlike a still-connected node whose slot assignment was lost.
    prev_removed: bool,
}

/// Brings the hover trail up to date with the removals since it was last looked at. Whether the
/// hovered node's flat-tree ancestry broke since it became hovered.
fn refresh_hover_trail(page: &PageDom) -> bool {
    let Some(prev) = page.hovered_raw() else { return false };
    let (now, prev_connected) = {
        let dom = page.dom.borrow();
        (dom.removal_count(), dom.is_connected(prev).unwrap_or(false))
    };
    let prev_flat_live = prev_connected && !hover_chain(page, prev).is_empty();
    let dom = page.dom.borrow();
    let mut trail = page.hover_trail.borrow_mut();
    let since = trail.mark;
    if now == since && prev_flat_live {
        return trail.removed;
    }
    trail.mark = now;
    let connected = |n: NodeId| dom.is_connected(n).unwrap_or(false);
    let slot_active_for_prev = |n: NodeId| {
        if dom.element(n).is_ok_and(|e| e.is_html() && &*e.name.local == "slot") {
            dom.assigned_slot_any(prev) == Some(n)
        } else {
            true
        }
    };
    if trail.removed {
        let prev_removed = trail.prev_removed;
        trail.chain.retain(|&n| connected(n) && (prev_removed || n == prev || slot_active_for_prev(n)));
        return true;
    }
    let removed = (now != since).then(|| dom.nodes_removed_since(since)).flatten();
    let prev_actually_removed = !prev_connected || removed.as_ref().is_some_and(|r| r.contains(&prev));
    let gone = !prev_flat_live || prev_actually_removed;
    if gone {
        trail.removed = true;
        trail.prev_removed = prev_actually_removed;
        match removed {
            Some(r) => trail.chain.retain(|&n| connected(n) && !r.contains(&n) && (prev_actually_removed || n == prev || slot_active_for_prev(n))),
            None => trail.chain.retain(|&n| connected(n) && (!prev_actually_removed || n != prev) && (prev_actually_removed || n == prev || slot_active_for_prev(n))),
        }
    }
    gone
}

/// The target of a compatibility mouse event (or the next pointer event) whose preceding target
/// `target` left the document in a listener: the nearest ancestor still connected, as Chrome
/// retargets it. Only for a target that is the hovered one (its trail is known).
fn live_target(page: &Rc<PageDom>, target: NodeId, tkey: TargetKey) -> (NodeId, TargetKey) {
    let flat_live = |n: NodeId| {
        page.dom.borrow().is_connected(n).unwrap_or(false) && !hover_chain(page, n).is_empty()
    };
    if flat_live(target) || page.hovered_raw() != Some(target) {
        return (target, tkey);
    }
    refresh_hover_trail(page);
    let dom = page.dom.borrow();
    let trail = page.hover_trail.borrow();
    let candidates: Vec<NodeId> = trail
        .chain
        .iter()
        .copied()
        .filter(|&n| dom.is_connected(n).unwrap_or(false) && dom.element(n).is_ok())
        .collect();
    drop(trail);
    drop(dom);
    for n in candidates {
        if !hover_chain(page, n).is_empty() {
            if let Some(k) = page.dom.borrow().node_key(n) {
                return (n, k);
            }
        }
    }
    (target, tkey)
}

/// Nodes that receive leave (innermost first) and enter (innermost first)
/// when the hovered node changes from the one whose ancestor chain is `left` to the one whose
/// chain is `entered`: each chain up to, excluding, their common ancestor.
fn boundary_chains(mut left: Vec<NodeId>, mut entered: Vec<NodeId>) -> (Vec<NodeId>, Vec<NodeId>) {
    while let (Some(a), Some(b)) = (left.last(), entered.last()) {
        if a != b {
            break;
        }
        left.pop();
        entered.pop();
    }
    (left, entered)
}

/// Chrome's boundary events from `prev` to `target`: out, leave (inner to
/// outer), over, enter (outer to inner), for pointer then mouse events. Out
/// and leave carry `target` as `relatedTarget`, over and enter carry `prev`.
/// A `prev` that is no longer connected gets no out or leave events
/// (BoundaryEventDispatcher::SendBoundaryEvents).
/// Compatibility mouse events of a touch tap (`touch`: its pointer id) fire
/// no mouse-type pointer events.
fn dispatch_boundary_events(
    page: &Rc<PageDom>,
    prev: Option<NodeId>,
    target: NodeId,
    tkey: TargetKey,
    m: &MouseInput,
    touch: Option<i32>,
) {
    let _ = dispatch_boundary_events_phase(page, prev, target, tkey, m, touch, true);
}

fn dispatch_boundary_events_phase(
    page: &Rc<PageDom>,
    prev: Option<NodeId>,
    target: NodeId,
    tkey: TargetKey,
    m: &MouseInput,
    touch: Option<i32>,
    fire_mouse_now: bool,
) -> Option<PendingMouseBoundary> {
    // A `prev` removed from the document since it was hovered (also one inserted again) gets no
    // out or leave, and the ancestors that survived the removal count as already entered.
    let prev_removed = refresh_hover_trail(page);
    let prev_gone = prev_removed && page.hover_trail.borrow().prev_removed;
    let prev_connected = !prev_gone && prev.is_some_and(|p| page.dom.borrow().is_connected(p).unwrap_or(false));
    let prev_chain = match prev {
        Some(_) if prev_removed => page.hover_trail.borrow().chain.clone(),
        Some(p) => hover_chain(page, p),
        None => Vec::new(),
    };
    let target_chain = hover_chain(page, target);
    *page.hover_trail.borrow_mut() = HoverTrail {
        chain: target_chain.clone(),
        mark: page.dom.borrow().removal_count(),
        removed: false,
        prev_removed: false,
    };
    let (left, entered) = boundary_chains(prev_chain, target_chain);
    let connected = |n: NodeId| page.dom.borrow().is_connected(n).unwrap_or(false);
    let prev_key = prev.and_then(|p| key_of(page, p));
    // The new `:hover` state comes first: the boundary events observe it, as in Chrome (WPT
    // css/selectors `hover-boundary-events`: `#a` no longer matches during its `mouseout`).
    let doc = page.document();
    let _ = page.dom.borrow_mut().set_hovered(doc, Some(target));
    page.set_hovered(Some(target));
    page.hover_check_stamp.set(current_hover_stamp(page, m));
    // pyro: speculation rules' hover eagerness (a hook that only posts a task).
    if let Some(hooks) = page.hooks().filter(|hooks| hooks.wants_link_hover()) {
        hooks.link_hover(closest_link(page, target));
    }
    // An event nobody listens for is not made (see `fire_mouse`).
    let boundary = |iface: EventInterface, ty: &str, at: TargetKey, cancelable: bool, related: Option<TargetKey>| {
        if crate::target::unheard_input(page, ty, at, cancelable, None) {
            return;
        }
        let ev = mouse_event(page, iface, ty, m, cancelable);
        ev.fields.borrow_mut().related_target = related;
        fire(page, at, &ev);
    };
    if touch.is_none() {
        if let Some(p) = prev_key.filter(|_| prev_connected) {
            boundary(EventInterface::PointerEvent, "pointerout", p, true, Some(tkey));
        }
        for &n in left.iter().filter(|&&n| connected(n)) {
            if let Some(k) = key_of(page, n) {
                boundary(EventInterface::PointerEvent, "pointerleave", k, false, Some(tkey));
            }
        }
        boundary(EventInterface::PointerEvent, "pointerover", tkey, true, prev_key);
        // A node a listener removed in the meantime hears no enter.
        for &n in entered.iter().rev().filter(|&&n| connected(n)) {
            if let Some(k) = key_of(page, n) {
                boundary(EventInterface::PointerEvent, "pointerenter", k, false, prev_key);
            }
        }
    }
    let skip_mouse = touch.is_none() && page.compat_mouse_hovered.take() == Some(target);
    let pending_mouse = PendingMouseBoundary {
        prev_key,
        prev_connected,
        left,
        tkey,
        entered: entered.clone(),
    };
    if fire_mouse_now && !skip_mouse {
        dispatch_mouse_boundary(page, m, &pending_mouse);
    }
    // Interest invokers (`interestfor`) gain interest from what the pointer entered and lose it
    // when it left them and their targets; a touch tap is no hover.
    if touch.is_none() {
        crate::interest::hover_changed(page, &entered, Some(target));
    }
    (!fire_mouse_now && !skip_mouse).then_some(pending_mouse)
}

/// Compatibility mouse boundary events when `pointerdown` or `pointerup` removed `prev_target` and
/// retargeted the compatibility mouse event to `target`.
fn compat_mouse_retarget_boundary(
    page: &Rc<PageDom>,
    prev_target: NodeId,
    prev_tkey: TargetKey,
    target: NodeId,
    tkey: TargetKey,
    m: &MouseInput,
) {
    let prev_removed = refresh_hover_trail(page);
    let prev_connected = !prev_removed && page.dom.borrow().is_connected(prev_target).unwrap_or(false);
    let prev_chain = if prev_removed {
        page.hover_trail.borrow().chain.clone()
    } else {
        hover_chain(page, prev_target)
    };
    let target_chain = hover_chain(page, target);
    let (left, entered) = boundary_chains(prev_chain, target_chain);
    let pm = PendingMouseBoundary {
        prev_key: Some(prev_tkey),
        prev_connected,
        left,
        tkey,
        entered,
    };
    dispatch_mouse_boundary(page, m, &pm);
    page.compat_mouse_hovered.set(Some(target));
}

/// The pointer left this document for another frame's content (CDP routes a mouse event to the innermost frame
/// under it, so the document it came from is told here): `pointerout` at what was hovered and `pointerleave` along
/// its chain up to the document, then the mouse twins, as when the pointer leaves the page. The document is then
/// hovered by nothing and has no pointer (its next `movementX/Y` start from zero). `relatedTarget` is null: the
/// element across the boundary is in another document. A pointer captured in this document stays with it.
pub fn pointer_left_document(page: &Rc<PageDom>, fallback: &MouseInput) {
    let c = page.mouse_capture.get();
    if page.is_disposed() || c.current.is_some() || c.pending.is_some() {
        return;
    }
    let last = page.pointer.borrow_mut().take();
    page.pointer_from_touch.set(false);
    let Some(prev) = page.hovered_raw() else { return };
    let m = MouseInput { x: last.as_ref().map_or(fallback.x, |p| p.x), y: last.as_ref().map_or(fallback.y, |p| p.y), movement: (0.0, 0.0), ..fallback.clone() };
    let prev_removed = refresh_hover_trail(page);
    let prev_gone = prev_removed && page.hover_trail.borrow().prev_removed;
    let prev_connected = !prev_gone && page.dom.borrow().is_connected(prev).unwrap_or(false);
    let chain = if prev_removed { page.hover_trail.borrow().chain.clone() } else { hover_chain(page, prev) };
    let doc = page.document();
    let _ = page.dom.borrow_mut().set_hovered(doc, None);
    page.set_hovered(None);
    page.hover_check_stamp.set(None);
    *page.hover_trail.borrow_mut() = HoverTrail::default();
    page.layout().set_pointer(None);
    let connected = |n: NodeId| page.dom.borrow().is_connected(n).unwrap_or(false);
    let boundary = |iface: EventInterface, ty: &str, at: TargetKey, cancelable: bool| {
        if crate::target::unheard_input(page, ty, at, cancelable, None) {
            return;
        }
        fire(page, at, &mouse_event(page, iface, ty, &m, cancelable));
    };
    for (iface, [out, leave]) in [
        (EventInterface::PointerEvent, ["pointerout", "pointerleave"]),
        (EventInterface::MouseEvent, ["mouseout", "mouseleave"]),
    ] {
        if let Some(k) = key_of(page, prev).filter(|_| prev_connected) {
            boundary(iface, out, k, true);
        }
        for &n in chain.iter().filter(|&&n| connected(n)) {
            if let Some(k) = key_of(page, n) {
                boundary(iface, leave, k, false);
            }
        }
    }
    crate::interest::hover_changed(page, &[], None);
}

/// The pointer is over a child frame's content: in this (the parent) document it is over the frame's owner element
/// `owner`, which gets the boundary events from what was hovered before (no-op when it already is hovered).
pub fn pointer_over_frame_owner(page: &Rc<PageDom>, owner: NodeId, m: &MouseInput) {
    let c = page.mouse_capture.get();
    if page.is_disposed() || c.current.is_some() || c.pending.is_some() {
        return;
    }
    *page.pointer.borrow_mut() = Some(m.clone());
    hover_capture_target(page, owner, m);
}

/// The pointer is now over `target`, the node that captured it: boundary events from what was
/// hovered (pointer capture §4.1.1; no-op when it already is).
pub(crate) fn hover_capture_target(page: &Rc<PageDom>, target: NodeId, m: &MouseInput) {
    let prev = page.hovered();
    if prev == Some(target) && !refresh_hover_trail(page) {
        return;
    }
    if let Some(tkey) = key_of(page, target) {
        dispatch_boundary_events(page, prev, target, tkey, m, None);
    }
}

/// The pointer lost its capture: it is over whatever is under it again.
pub(crate) fn hover_under_pointer(page: &Rc<PageDom>, m: &MouseInput) {
    let Some(hit) = pointer_target(page, m.x, m.y, true) else { return };
    hover_capture_target(page, hit, m);
}

/// Delay of the hover update after the hovered element is removed: Chromium
/// updates hover for content that changed under a stationary pointer on its
/// fake-mouse-move timer (~100 ms, measured 110 ms), not in the mutating task.
/// Frameworks rely on that: React detaches a removed node's fiber in passive
/// effects after the commit, and only then treats an over event whose
/// relatedTarget is that node as an enter (the @povio/ui QueryAutocomplete
/// static-to-live handoff in TOS needs this onMouseEnter).
const HOVER_UPDATE_DELAY: std::time::Duration = std::time::Duration::from_millis(100);

#[inline]
fn current_hover_stamp(
    page: &PageDom,
    m: &MouseInput,
) -> Option<(NodeId, ((u64, u64, u32, u32), u64), u64, u64)> {
    if page.has_dirty_cssom_sheets.get() {
        return None;
    }
    let dom = page.dom.try_borrow().ok()?;
    let layout = page.try_layout()?;
    Some((page.document(), layout.observation_stamp(&dom), m.x.to_bits(), m.y.to_bits()))
}

#[inline]
fn hover_state_unchanged(page: &PageDom, m: &MouseInput) -> bool {
    !page.pointer_from_touch.get()
        && !page.hover_dirty_on_frame.get()
        && page.moving_animation_frame_interval().is_none()
        && page
            .dom
            .try_borrow()
            .ok()
            .is_some_and(|dom| page.hover_trail.borrow().mark == dom.removal_count())
        && current_hover_stamp(page, m).is_some_and(|s| page.hover_check_stamp.get() == Some(s))
}

/// After a task changes the document, re-hit-test the stationary pointer.
/// An overlay can cover a still-connected trigger just as removal can expose
/// another element. Boundary events run after passive effects, without a move.
pub(crate) fn update_hover_after_task(page: &Rc<PageDom>) {
    if page.hover_update_queued.get() || page.hovered_raw().is_none() {
        return;
    }
    let Some(m) = page.pointer.borrow().clone() else { return };
    if hover_state_unchanged(page, &m) {
        return;
    }
    let Some(hooks) = page.hooks() else { return };
    page.hover_update_queued.set(true);
    let weak = Rc::downgrade(page);
    hooks.post_delayed_task(
        HOVER_UPDATE_DELAY,
        Box::new(move || {
            if let Some(page) = weak.upgrade() {
                if page.hover_update_queued.replace(false) {
                    update_hover_now(&page);
                }
            }
        }),
    );
}

/// Refreshes `:hover` at the start of a rendering update after `moveBefore` moved elements under
/// a stationary pointer (WPT `dom/nodes/moveBefore/hover-style-update.html`).
pub fn flush_move_hover(page: &Rc<PageDom>) {
    if page.hover_dirty_on_frame.replace(false) {
        update_hover_now(page);
    }
}

/// Flush any queued hover re-hit-test during the rendering update (before rAF callbacks).
pub fn flush_hover_update(page: &Rc<PageDom>) {
    if page.hover_update_queued.replace(false) {
        update_hover_now(page);
    }
}

fn update_hover_now(page: &Rc<PageDom>) {
    // Pointer capture owns the target until release, even if layout changes.
    let capture = page.mouse_capture.get();
    if capture.current.is_some() || capture.pending.is_some() || crate::pointer_lock::target(page).is_some() {
        return;
    }
    if page.pointer_from_touch.get() {
        if refresh_hover_trail(page) {
            let dom = page.dom.borrow();
            let fallback = page
                .hover_trail
                .borrow()
                .chain
                .iter()
                .copied()
                .find(|&n| dom.is_connected(n).unwrap_or(false) && dom.element(n).is_ok());
            drop(dom);
            let doc = page.document();
            let _ = page.dom.borrow_mut().set_hovered(doc, fallback);
            page.set_hovered(fallback);
        }
        return;
    }
    let Some(prev) = page.hovered_raw() else { return };
    let Some(m) = page.pointer.borrow().clone() else { return };
    if hover_state_unchanged(page, &m) {
        return;
    }
    let Some(target) = pointer_target(page, m.x, m.y, true) else { return };
    if target == prev {
        if !refresh_hover_trail(page) {
            page.hover_check_stamp.set(current_hover_stamp(page, &m));
            return;
        }
        // Temporary removal and immediate re-insertion under the same surviving ancestor chain
        // (e.g. `parent.appendChild(child)` in a boundary listener) must not re-fire boundary
        // events on `target`.
        let new_chain = hover_chain(page, target);
        let dom = page.dom.borrow();
        let same_surviving = dom.is_connected(prev).unwrap_or(false)
            && !new_chain.is_empty()
            && page
                .hover_trail
                .borrow()
                .chain
                .iter()
                .filter(|&&n| dom.is_connected(n).unwrap_or(false))
                .all(|n| new_chain.contains(n));
        if same_surviving {
            let now = dom.removal_count();
            drop(dom);
            *page.hover_trail.borrow_mut() = HoverTrail {
                chain: new_chain,
                mark: now,
                removed: false,
                prev_removed: false,
            };
            page.hover_check_stamp.set(current_hover_stamp(page, &m));
            return;
        }
    }
    let Some(tkey) = key_of(page, target) else { return };
    dispatch_boundary_events(page, Some(prev), target, tkey, &m, None);
}

/// CDP `Input.dispatchMouseEvent`. Returns an error when hit testing is not
/// possible (no element at the point).
pub fn dispatch_mouse(page: &Rc<PageDom>, kind: MouseKind, m: &MouseInput) -> Result<(), String> {
    dispatch_mouse_intercepting_drags(page, kind, m, false).map(|_| ())
}

/// `dispatch_mouse` under CDP `Input.setInterceptDrags`. With
/// `intercept_drags`, a left-button move past the drag threshold from a
/// draggable source starts a native drag: `dragstart` fires on the source
/// and, unless canceled, the drag data is returned for
/// `Input.dragIntercepted`; `dispatch_drag` then drives the drag. Without
/// interception no native drag starts (there is no OS drag loop).
/// Elements a press in which does not select document text: form controls
/// (with their own selection) and editable content.
fn press_selects_text(dom: &Dom, target: NodeId) -> bool {
    if crate::editing::editing_host(dom, target).is_some() {
        return false;
    }
    let mut cur = Some(target);
    while let Some(e) = cur {
        if dom.element(e).is_ok_and(|el| {
            el.is_html()
                && matches!(&*el.name.local, "input" | "textarea" | "select" | "button" | "option" | "optgroup")
        }) {
            return false;
        }
        cur = dom.parent_element(e).ok().flatten();
    }
    true
}

/// The text of the selection of text control `el`, when it is not empty.
fn control_selected_text(dom: &Dom, el: NodeId) -> Option<String> {
    if !is_text_control(dom, el) {
        return None;
    }
    let (start, end) = dom.selection(el).ok().filter(|(s, e)| s < e)?;
    let value = dom.value(el).ok()?;
    let units: Vec<u16> = value.encode_utf16().collect();
    let text = units.get(start as usize..(end as usize).min(units.len()))?;
    Some(String::from_utf16_lossy(text))
}

/// The text of the document selection when the point (`x`, `y`) on `target` is on a word inside it:
/// what a drag from there carries. (Text controls keep their own selection: [`control_selection_drag`].)
fn doc_selection_drag(page: &Rc<PageDom>, target: NodeId, x: f64, y: f64) -> Option<String> {
    let (a, f) = crate::editing::selection(page)?;
    let (start, end) = {
        let dom = page.dom.borrow();
        // (Editable content places its caret at the press: no selection is left to drag.)
        if crate::editing::editing_host(&dom, target).is_some() || !press_selects_text(&dom, target) {
            return None;
        }
        let (start, end) = if crate::range::compare_boundary_points_dom(&dom, a, f) <= 0 { (a, f) } else { (f, a) };
        if start == end {
            return None;
        }
        let layout = page.layout();
        let (node, offset, on_text) = layout.caret_from_point(&dom, target, x, y, &|_| true)?;
        let at = (node, offset);
        if !on_text
            || crate::range::compare_boundary_points_dom(&dom, start, at) > 0
            || crate::range::compare_boundary_points_dom(&dom, at, end) > 0
        {
            return None;
        }
        (start, end)
    };
    let text = crate::edit_commands::selection_text(page, start, end);
    (!text.is_empty()).then_some(text)
}

/// The text control a press at `m` on `target` lands on the selected text of: its selection is what
/// a drag from there carries (`text/plain`), dragstart going to the control.
fn control_selection_drag(page: &Rc<PageDom>, target: NodeId, m: &MouseInput) -> Option<NodeId> {
    let dom = page.dom.borrow();
    let (start, end) = dom.selection(target).ok().filter(|(s, e)| s < e)?;
    control_selected_text(&dom, target)?;
    let layout = page.layout();
    // A point past the end of the text resolves to the end of the value (Blink asks whether the
    // selection contains the position under the point): when the selection runs to the end, the
    // blank space after the last line's text, up to the control's edge, is on it.
    let at_end = end == pyro_dom::dom::utf16_len(&dom.edit_value(target).ok()?);
    let right = layout.client_rect(&dom, target).map_or(f64::MIN, |r| r.x + r.width);
    let rects = layout.value_range_rects(&dom, target, start, end);
    let last = rects.len().saturating_sub(1);
    rects
        .iter()
        .enumerate()
        .any(|(i, r)| {
            let edge = if at_end && i == last { (r.x + r.width).max(right) } else { r.x + r.width };
            m.x >= r.x && m.x < edge && m.y >= r.y && m.y < r.y + r.height
        })
        .then_some(target)
}

/// Whether a press at `m` on `target` is on a word of the text of an editing host or a textarea that
/// `source` (the draggable element the press would drag) is, or contains. A `draggable` element
/// inside the host does not count: it is dragged as usual. An `<input>` is not part of this: Chrome
/// drags a draggable text input from its text as well (measured; WPT draggable_input_text fails there).
fn press_on_editable_text(page: &Rc<PageDom>, source: NodeId, target: NodeId, m: &MouseInput) -> bool {
    let dom = page.dom.borrow();
    let textarea = {
        let mut cur = Some(target);
        let mut found = None;
        while let Some(c) = cur {
            if dom.element(c).is_ok_and(|e| e.is_html() && &*e.name.local == "textarea") {
                found = Some(c);
                break;
            }
            cur = dom.parent_element(c).ok().flatten();
        }
        found
    };
    if let Some(ta) = textarea {
        if source != ta && !dom.contains(source, ta).unwrap_or(false) {
            return false;
        }
        // The value is not a laid-out text node: its lines' boxes are the text.
        let layout = page.layout();
        return layout
            .value_range_rects(&dom, ta, 0, u32::MAX)
            .iter()
            .any(|r| r.width > 0.0 && m.x >= r.x && m.x < r.x + r.width && m.y >= r.y && m.y < r.y + r.height);
    }
    let Some(host) = crate::editing::editing_host(&dom, target) else { return false };
    if source != host && !dom.contains(source, host).unwrap_or(false) {
        return false;
    }
    let layout = page.layout();
    matches!(layout.caret_from_point(&dom, target, m.x, m.y, &|_| true), Some((_, _, true)))
}

/// The anchor of a native text selection drag: the caret at the press, its
/// node's parent and index there (a removed anchor continues from that
/// position, as a live range would), and whether `selectstart` let the
/// selection start (a canceled one is fired again on each move).
#[derive(Copy, Clone, Debug)]
pub(crate) struct TextDrag {
    anchor: (NodeId, u32),
    parent: Option<NodeId>,
    index: u32,
    started: bool,
}

/// The caret under the pointer within `target` (the element there), and the
/// node `selectstart` targets: the text when the point is on it, else the
/// element. An element without visible text under it is its own caret
/// position (offset 0), as in Chromium.
fn rect_gap(p: f64, lo: f64, len: f64) -> f64 {
    if p < lo { lo - p } else if p > lo + len { p - lo - len } else { 0.0 }
}

fn img_caret_in(page: &PageDom, dom: &pyro_dom::Dom, target: NodeId, m: &MouseInput, selectable: bool) -> Option<((NodeId, u32), NodeId)> {
    let layout = page.layout();
    let is_img = |n: NodeId| {
        dom.element(n).is_ok_and(|e| e.is_html() && &*e.name.local == "img")
            && (!selectable || !layout.user_select_none(dom, n))
    };
    let mut best: Option<((f64, f64), (NodeId, u32), NodeId)> = None;
    for node in dom.descendants(target).into_iter().flatten() {
        if !is_img(node) {
            continue;
        }
        let rect = layout.bounding_client_rect(dom, node);
        if rect.width <= 0.0 || rect.height <= 0.0 {
            continue;
        }
        let (Ok(Some(parent)), Ok(index)) = (dom.parent(node), dom.index_in_parent(node)) else {
            continue;
        };
        let key = (rect_gap(m.y, rect.y, rect.height), rect_gap(m.x, rect.x, rect.width));
        if best.as_ref().is_none_or(|b| key < b.0) {
            let off = if m.x >= rect.x + rect.width / 2.0 { index + 1 } else { index };
            best = Some((key, (parent, off), node));
        }
    }
    best.map(|(_, pt, node)| (pt, node))
}

fn caret_in(page: &Rc<PageDom>, target: NodeId, m: &MouseInput, selectable: bool) -> ((NodeId, u32), NodeId) {
    let dom = page.dom.borrow();
    let layout = page.layout();
    let filter = |n: NodeId| !selectable || !layout.user_select_none(&dom, n);
    let text_hit = layout.caret_from_point(&dom, target, m.x, m.y, &filter);
    if let Some((node, offset, true)) = text_hit {
        return ((node, offset), node);
    }
    if let Some((pt, img)) = img_caret_in(page, &dom, target, m, selectable) {
        let use_img = match text_hit {
            None => true,
            Some((text_node, _, false)) => {
                let img_rect = layout.bounding_client_rect(&dom, img);
                let text_rect = layout.text_rect(&dom, text_node);
                text_rect.is_none_or(|tr| {
                    (rect_gap(m.y, img_rect.y, img_rect.height), rect_gap(m.x, img_rect.x, img_rect.width))
                        <= (rect_gap(m.y, tr.y, tr.height), rect_gap(m.x, tr.x, tr.width))
                })
            }
            Some((_, _, true)) => false,
        };
        if use_img {
            return (pt, img);
        }
    }
    match text_hit {
        Some((node, offset, on_text)) => ((node, offset), if on_text { node } else { target }),
        None => ((target, 0), target),
    }
}

/// Native text selection, as Chromium's mouse selection: a primary press
/// (not canceled, outside controls, editable content and drag sources) on
/// selectable content fires `selectstart` at the node under the pointer
/// and, unless canceled (or the handler removed the position), collapses
/// the selection to the caret there. A press beside the text of a
/// focusable element only focuses it.
fn text_select_press(page: &Rc<PageDom>, target: NodeId, m: &MouseInput) {
    {
        let dom = page.dom.borrow();
        if !press_selects_text(&dom, target) || page.layout().user_select_none(&dom, target) {
            return;
        }
    }
    let (caret, event_target) = caret_in(page, target, m, true);
    if event_target != caret.0 && caret.0 != target && page.dom.borrow().is_focusable(target).unwrap_or(false) {
        return;
    }
    let before_focus = page.dom.borrow().focused(page.document()).ok().flatten();
    let started = fire_simple(page, event_target, "selectstart", true, true);
    let (parent, index) = {
        let dom = page.dom.borrow();
        if !dom.is_connected(caret.0).unwrap_or(false) {
            return;
        }
        let parent = dom.parent_element(caret.0).ok().flatten();
        let index = parent
            .and_then(|p| dom.children(p).ok().and_then(|mut c| c.position(|n| n == caret.0)))
            .unwrap_or(0) as u32;
        (parent, index)
    };
    if started {
        crate::editing::set_selection(page, caret, caret);
    }
    let focus_moved_to_control = {
        let dom = page.dom.borrow();
        let after = dom.focused(page.document()).ok().flatten();
        after != before_focus && after.is_some_and(|f| is_text_control(&dom, f))
    };
    if !focus_moved_to_control {
        page.text_drag.set(Some(TextDrag { anchor: caret, parent, index, started }));
    }
}

/// The drag's anchor now: the press caret, or where its removed node was
/// (the text node now at that position, else the parent there).
fn live_anchor(page: &Rc<PageDom>, drag: &TextDrag) -> Option<(NodeId, u32)> {
    let dom = page.dom.borrow();
    if dom.is_connected(drag.anchor.0).unwrap_or(false) {
        return Some(drag.anchor);
    }
    let parent = drag.parent.filter(|&p| dom.is_connected(p).unwrap_or(false))?;
    let children: Vec<NodeId> = dom.children(parent).ok()?.collect();
    match children.get(drag.index as usize) {
        Some(&c) if dom.node_type(c).ok() == Some(pyro_dom::NodeType::Text) => Some((c, 0)),
        _ => Some((parent, (drag.index as usize).min(children.len()) as u32)),
    }
}

/// A move with the primary button down extends the selection to the caret
/// under the pointer; over `user-select: none` content it stops at the
/// edge of the selectable text before (or after) it.
fn text_select_move(page: &Rc<PageDom>, target: NodeId, m: &MouseInput) {
    let Some(mut drag) = page.text_drag.get() else { return };
    let Some(anchor) = live_anchor(page, &drag) else { return };
    if !drag.started {
        if !fire_simple(page, anchor.0, "selectstart", true, true) {
            return;
        }
        drag.started = true;
        page.text_drag.set(Some(drag));
    }
    let anchor_editable = crate::editing::editing_host(&page.dom.borrow(), anchor.0).is_some();
    let (hit, _) = caret_in(page, target, m, false);
    let focus = {
        let dom = page.dom.borrow();
        let layout = page.layout();
        if !anchor_editable
            && (layout.user_select_none(&dom, target) || layout.user_select_none(&dom, hit.0))
            && crate::editing::selection(page).is_none_or(|(a, f)| a == f)
        {
            return;
        }
        if !layout.user_select_none(&dom, hit.0) {
            Some(hit)
        } else {
            let host = anchor_editable.then(|| crate::editing::editing_host(&dom, anchor.0)).flatten();
            let after = crate::editing::compare(page, (hit.0, 0), anchor) > 0;
            let result = layout.text_result(&dom);
            let runs = result.text_runs.iter().filter(|r| {
                dom.is_connected(r.node).unwrap_or(false)
                    && !layout.user_select_none(&dom, r.node)
                    && crate::editing::editing_host(&dom, r.node) == host
            });
            if after {
                runs.filter(|r| crate::editing::compare(page, (r.node, r.end), (hit.0, 0)) < 0)
                    .map(|r| (r.node, r.end))
                    .max_by(|a, b| crate::editing::compare(page, *a, *b).cmp(&0))
            } else {
                runs.filter(|r| crate::editing::compare(page, (r.node, r.start), (hit.0, 0)) > 0)
                    .map(|r| (r.node, r.start))
                    .min_by(|a, b| crate::editing::compare(page, *a, *b).cmp(&0))
            }
        }
    };
    let live = |n: NodeId| page.dom.borrow().is_connected(n).unwrap_or(false);
    if let Some(f) = focus.filter(|f| live(f.0) && live(anchor.0)) {
        crate::editing::set_selection(page, anchor, f);
    }
}

fn control_caret_offset(page: &Rc<PageDom>, target: NodeId, x: f64, y: f64) -> Option<u32> {
    let dom = page.dom.borrow();
    if !crate::editing::is_text_entry_control(&dom, target) {
        return None;
    }
    let value = dom.value(target).unwrap_or_default();
    let utf16_len = pyro_dom::dom::utf16_len(&value);
    let layout = page.layout();
    let mut best: Option<((f64, f64), u32)> = None;
    for i in 0..=utf16_len {
        for r in layout.value_range_rects(&dom, target, i, i) {
            let dy = if y < r.y { r.y - y } else if y > r.y + r.height { y - (r.y + r.height) } else { 0.0 };
            let dx = (x - r.x).abs();
            let key = (dy, dx);
            if best.is_none_or(|(b, _)| key < b) {
                best = Some((key, i));
            }
        }
    }
    best.map(|(_, i)| i)
}

fn collapse_control_caret_at_point(page: &Rc<PageDom>, target: NodeId, x: f64, y: f64) -> Option<u32> {
    let off = control_caret_offset(page, target, x, y)?;
    let mut dom = page.dom.borrow_mut();
    let prev = dom.selection(target).ok();
    if dom.set_selection_range(target, off, off).is_ok() && prev != Some((off, off)) {
        drop(dom);
        crate::editing::queue_selectionchange(page);
    }
    Some(off)
}

fn control_select_move(page: &Rc<PageDom>, m: &MouseInput) {
    let Some((ctrl, anchor)) = page.control_drag.get() else { return };
    let valid = {
        let dom = page.dom.borrow();
        dom.is_connected(ctrl).unwrap_or(false)
            && crate::editing::is_text_entry_control(&dom, ctrl)
            && dom.focused(page.document()).ok().flatten() == Some(ctrl)
    };
    if !valid {
        page.control_drag.set(None);
        return;
    }
    let Some(off) = control_caret_offset(page, ctrl, m.x, m.y) else { return };
    let (s, e, backward) = if off < anchor { (off, anchor, true) } else { (anchor, off, false) };
    let mut dom = page.dom.borrow_mut();
    let prev = dom.selection(ctrl).ok();
    let prev_dir = dom.selection_direction(ctrl).ok().flatten();
    if dom.set_selection_range(ctrl, s, e).is_ok() {
        let _ = dom.set_selection_direction(ctrl, Some(backward));
        if prev != Some((s, e)) || prev_dir != Some(backward) {
            drop(dom);
            crate::editing::queue_control_selectionchange(page, ctrl);
            if s != e {
                queue_simple(page, ctrl, "select", true, false);
            }
        }
    }
}

pub fn dispatch_mouse_intercepting_drags(
    page: &Rc<PageDom>,
    kind: MouseKind,
    m: &MouseInput,
    intercept_drags: bool,
) -> Result<Option<DragData>, String> {
    // HTML activation-triggering input events: for the mouse, mousedown (pointerdown) only; pointerup
    // triggers activation for other pointer types, and this is the mouse. A release grants none, so one
    // click whose mousedown handler consumed the activation leaves none for its click handler.
    if kind == MouseKind::Pressed {
        page.notify_input_activation();
    }
    dispatch_mouse_inner(page, kind, m, intercept_drags, None, None, false, None)
}

pub fn dispatch_wheel_with_remainder(
    page: &Rc<PageDom>,
    m: &MouseInput,
) -> Result<(f64, f64), String> {
    let mut rem = (0.0, 0.0);
    let _ = dispatch_mouse_inner(page, MouseKind::Wheel, m, false, None, None, false, Some(&mut rem))?;
    Ok(rem)
}

/// Continues scrolling along an ancestor document's scroll chain starting from a child frame's
/// `<iframe>` owner element when the child frame left unconsumed wheel deltas.
pub fn chain_wheel_from_element(
    page: &Rc<PageDom>,
    owner: NodeId,
    delta_x: f64,
    delta_y: f64,
) -> (f64, f64) {
    let (moved, rem_x, rem_y) =
        page.layout.borrow_mut().wheel_scroll_status(&page.dom.borrow(), owner, delta_x, delta_y);
    fire_wheel_scrolls(page, moved);
    (rem_x, rem_y)
}

fn fire_wheel_scrolls(page: &Rc<PageDom>, moved: Vec<pyro_dom::layout::ScrollTarget>) {
    let snap_backs = page.layout.borrow_mut().take_wheel_snap_backs();
    for (target, from, to) in &snap_backs {
        let node = match target {
            pyro_dom::layout::ScrollTarget::Viewport => None,
            pyro_dom::layout::ScrollTarget::Container(node) => Some(*node),
        };
        {
            let dom = page.dom.borrow();
            let mut layout = page.layout.borrow_mut();
            layout.set_scroll_position(&dom, node, *from);
        }
        crate::layout_api::queue_scroll(page, node, false);
        crate::smooth_scroll::start(page, node, *from, *to, &crate::smooth_scroll::Waiter::new());
    }
    for scrolled in moved {
        if snap_backs.iter().any(|(t, _, _)| *t == scrolled) {
            continue;
        }
        let node = match scrolled {
            pyro_dom::layout::ScrollTarget::Viewport => None,
            pyro_dom::layout::ScrollTarget::Container(node) => Some(node),
        };
        crate::layout_api::fire_scroll(page, node);
    }
}

pub fn dispatch_mouse_skip_raw(page: &Rc<PageDom>, m: &MouseInput) -> Result<(), String> {
    dispatch_mouse_inner(page, MouseKind::Moved, m, false, None, None, true, None).map(|_| ())
}

pub fn mouse_has_capture(page: &PageDom) -> bool {
    crate::pointer_capture::mouse_has_capture(page)
}

pub fn mouse_pending_capture(page: &PageDom) -> bool {
    crate::pointer_capture::mouse_pending_capture(page)
}

pub fn flush_mouse_capture_lost(page: &Rc<PageDom>, m: &MouseInput) {
    crate::pointer_capture::process_pending_capture(page, m);
}

/// How long a wheel transaction survives without wheel input (Chromium's wheel latching timeout).
const WHEEL_TRANSACTION_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(500);
/// How far (CSS px) the pointer may stray from where a wheel transaction began before it ends.
const WHEEL_TRANSACTION_SLOP: f64 = 5.0;

/// A wheel transaction: the element the latest wheel input targeted, which later wheel input keeps targeting
/// while the pointer stays put, the element stays where it was and rendered, and the input keeps coming.
#[derive(Clone, Copy)]
pub(crate) struct WheelLatch {
    node: NodeId,
    at: std::time::Instant,
    point: (f64, f64),
    parent: Option<NodeId>,
    prev: Option<NodeId>,
}

impl WheelLatch {
    fn new(page: &PageDom, node: NodeId, m: &MouseInput, at: std::time::Instant) -> Self {
        let dom = page.dom.borrow();
        WheelLatch {
            node,
            at,
            point: (m.x, m.y),
            parent: dom.parent(node).ok().flatten(),
            prev: dom.prev_sibling(node).ok().flatten(),
        }
    }

    /// Whether the transaction goes on with the wheel input `m` at `now`.
    fn holds(&self, page: &PageDom, m: &MouseInput, now: std::time::Instant) -> bool {
        if now.duration_since(self.at) >= WHEEL_TRANSACTION_TIMEOUT
            || (m.x - self.point.0).hypot(m.y - self.point.1) > WHEEL_TRANSACTION_SLOP
        {
            return false;
        }
        let dom = page.dom.borrow();
        dom.is_connected(self.node).unwrap_or(false)
            && dom.parent(self.node).ok().flatten() == self.parent
            && dom.prev_sibling(self.node).ok().flatten() == self.prev
            && !matches!(page.layout().computed_style_value(&dom, self.node, "display").as_str(), "none" | "contents")
    }
}

/// Mouse input; `touch` (the touch's pointer id) makes it the compatibility
/// mouse events of a tap: no mouse-type pointer events, and a `click` whose
/// pointerType is "touch", as Chrome's gesture tap.
fn dispatch_mouse_inner(
    page: &Rc<PageDom>,
    kind: MouseKind,
    m: &MouseInput,
    intercept_drags: bool,
    touch: Option<i32>,
    touch_capture: Option<NodeId>,
    skip_raw: bool,
    wheel_remainder: Option<&mut (f64, f64)>,
) -> Result<Option<DragData>, String> {
    // Pointer Lock: while an element holds the lock, it is the target of every mouse event, the position they report
    // is the frozen one, and no hover or capture applies (`crate::pointer_lock`).
    let locked = if touch.is_none() { crate::pointer_lock::target(page) } else { None };
    // Empty viewport space targets the root element, as Chromium hit-tests it.
    // A wheel transaction (Chromium's wheel latching): wheel input that follows the previous one closely goes to
    // the element the transaction began on, even when the scroll or the pointer has left it.
    let latched = if kind == MouseKind::Wheel && touch.is_none() && locked.is_none() {
        let now = std::time::Instant::now();
        let latch = page.wheel_latch.get().filter(|l| l.holds(page, m, now));
        let node = latch.map(|l| l.node).or_else(|| pointer_target(page, m.x, m.y, true));
        page.wheel_latch.set(node.map(|n| WheelLatch::new(page, n, m, now)));
        latch.map(|l| l.node)
    } else {
        None
    };
    let object_latched = if touch.is_none() && locked.is_none() && latched.is_none() && kind != MouseKind::Pressed && kind != MouseKind::Wheel {
        page.mouse_object_target.get().filter(|&n| {
            (m.buttons != 0 || kind == MouseKind::Released) && page.dom.borrow().is_connected(n).unwrap_or(false)
        })
    } else {
        None
    };
    let hit = match locked {
        Some((el, _, _)) => el,
        None if latched.is_some() => latched.unwrap(),
        None if object_latched.is_some() => object_latched.unwrap(),
        None => pointer_target(page, m.x, m.y, true)
            .or_else(|| {
                (touch.is_none()
                    && (m.buttons != 0
                        || page.mouse_capture.get().buttons_down
                        || crate::pointer_capture::mouse_has_capture(page)))
                .then(|| page.dom.borrow().document_element(page.document()).ok().flatten())
                .flatten()
            })
            .ok_or_else(|| "no element at point".to_owned())?,
    };
    // The pointer id `setPointerCapture` accepts for this mouse-like pointer: the mouse's or the pen's.
    if touch.is_none() {
        let id = if m.pen.is_some() { PEN_POINTER_ID } else { 1 };
        let mut c = page.mouse_capture.get();
        if c.pointer_id != id {
            c.pointer_id = id;
            page.mouse_capture.set(c);
        }
    }
    // Mouse pointer events (and their compatibility mouse events) go to the
    // capture target while there is one.
    let captured = match (touch, kind) {
        _ if locked.is_some() => None,
        (None, MouseKind::Pressed | MouseKind::Moved | MouseKind::Released) => {
            crate::pointer_capture::capture_target(page, m)
        }
        _ => None,
    };
    let target = captured.unwrap_or(hit);
    // pyro: a press on a classic scrollbar part, and the moves and release of the thumb drag it
    // starts, scroll (`scrollbar_drag.rs`); the press takes no focus, selection or click.
    let on_scrollbar = touch.is_none() && crate::scrollbar_drag::input(page, kind, m, target);
    // pyro: and, for a left release, the `::scroll-button()` of the target under the pointer (from
    // the same synced geometry: the click's default action needs no other).
    let release = matches!(kind, MouseKind::Released) && m.button == MouseButton::Left && touch.is_none();
    let (pseudo, scroll_button) = if captured.is_none() && locked.is_none() {
        let dom = page.dom.borrow();
        let key = pyro_dom::snapshot::render_key(target);
        match page.layout().synced_geometry_source(&dom) {
            Some(geometry) => (
                geometry.generated_hit(key, m.x, m.y),
                release.then(|| geometry.scroll_button_hit(key, m.x, m.y)).flatten(),
            ),
            None => (None, None),
        }
    } else { (None, None) };
    let Some(tkey) = key_of(page, target) else { return Err("stale target".into()) };
    // A press handler may open an overlay beneath a stationary pointer.
    // Reconcile boundaries before the next pointer event, including release:
    // otherwise the old trigger stays hovered and can open a stale tooltip.
    // `movementX/Y`: the screen delta from the previous mouse input of this document (0 for the
    // first one); only a move reports it, other events read 0.
    let moved_input;
    let m = if kind == MouseKind::Moved {
        let prev = page.pointer.borrow().as_ref().map(|p| (p.x, p.y));
        moved_input = MouseInput { movement: prev.map_or((0.0, 0.0), |(px, py)| (m.x - px, m.y - py)), ..m.clone() };
        &moved_input
    } else {
        m
    };
    // The hovered node was removed since it was hovered: Chrome's fake mouse move after the layout
    // update has re-targeted the pointer before the next real input arrives, so the boundary
    // events of the content now under the old position come first (the delayed task of
    // `update_hover_after_task` would run later than a prompt next input).
    if touch.is_none()
        && matches!(kind, MouseKind::Moved | MouseKind::Pressed | MouseKind::Released)
        && page.hovered_raw().is_some()
        && page.pointer.borrow().is_some()
        && refresh_hover_trail(page)
    {
        update_hover_now(page);
    }
    let mut pending_mouse = None;
    if matches!(kind, MouseKind::Moved | MouseKind::Pressed | MouseKind::Released) {
        // (The input as it came, also while locked: the next move's `movementX/Y` are measured from it.)
        *page.pointer.borrow_mut() = Some(m.clone());
        page.pointer_from_touch.set(touch.is_some());
        if locked.is_none() {
            page.layout().set_pointer(Some((m.x, m.y)));
            let prev = page.hovered();
            let pseudo_tag = match pseudo.as_ref() {
                Some(pyro_dom::geometry::GeneratedHit::Before) => Some(1),
                Some(pyro_dom::geometry::GeneratedHit::After) => Some(2),
                Some(pyro_dom::geometry::GeneratedHit::PickerSelect) => Some(3),
                Some(pyro_dom::geometry::GeneratedHit::Marker) => Some(8),
                Some(pyro_dom::geometry::GeneratedHit::BeforeMarker) => Some(9),
                Some(pyro_dom::geometry::GeneratedHit::AfterMarker) => Some(10),
                _ => None,
            };
            // (A hovered node that was removed, even if inserted again, is entered anew.)
            if prev != Some(target) || refresh_hover_trail(page) {
                let raw_active = kind == MouseKind::Moved
                    && !skip_raw
                    && touch.is_none()
                    && !crate::target::unheard(page, "pointerrawupdate")
                    && crate::secure_context::secure_page(page);
                pending_mouse = dispatch_boundary_events_phase(page, prev, target, tkey, m, touch, !raw_active);
            }
            if page.hovered() == Some(target) {
                let doc = page.document();
                let _ = page.dom.borrow_mut().set_hovered_with_pseudo(doc, Some(target), pseudo_tag);
            }
        }
    }
    // The events of a locked pointer report the position it was locked at.
    let frozen;
    let m = match locked {
        Some((_, x, y)) => {
            frozen = MouseInput { x, y, ..m.clone() };
            &frozen
        }
        None => m,
    };
    // A boundary listener may have removed the target (WPT mousemove_after_mouseover_target_removed).
    let target_removed = !page.dom.borrow().is_connected(target).unwrap_or(false) || hover_chain(page, target).is_empty();
    let (target, tkey) = live_target(page, target, tkey);
    match kind {
        MouseKind::Moved => {
            // The `pointermove` of a move whose boundary events took its target out of the document is
            // not fired (Chrome 134; WPT pointerevents/pointermove_after_pointerover_target_removed);
            // its compatibility `mousemove` goes to the nearest connected ancestor.
            if touch.is_none() && !target_removed {
                fire_pointer_move(page, tkey, m, None, pseudo.clone(), locked.is_some(), pending_mouse.take(), skip_raw);
            } else if let Some(pm) = pending_mouse.take() {
                dispatch_mouse_boundary(page, m, &pm);
            }
            if page.is_disposed() {
                return Ok(None);
            }
            // A listener may have removed the target: the compatibility event goes to its
            // nearest ancestor still in the document, as in Chrome.
            let (target, tkey) = live_target(page, target, tkey);
            if !(page.compat_mouse_suppressed.get() && m.buttons != 0) {
                fire_mouse(page, tkey, EventInterface::MouseEvent, "mousemove", m, true, pseudo.clone());
            }
            if let Some((_, x0, y0)) = page.opened_select_on_down.get() {
                if (m.x - x0).abs() > 0.5 || (m.y - y0).abs() > 0.5 {
                    page.opened_select_on_down.set(None);
                }
            }
            if m.buttons & 1 != 0 && locked.is_none() {
                menu_drag_move(page, target);
                if !resize_drag_move(page, m) {
                    control_select_move(page, m);
                    text_select_move(page, target, m);
                    range_drag_move(page, m);
                }
            }
            if intercept_drags && locked.is_none() {
                return Ok(start_drag(page, target, m));
            }
        }
        MouseKind::Pressed => {
            // A right press (the context menu) light-dismisses nothing, as in Chromium: a
            // popover its `contextmenu` handler shows stays open.
            if m.button != MouseButton::Right && locked.is_none() {
                crate::popover::light_dismiss(page, target, m.x, m.y, true);
            }
            // Another button pressed while one is already down (a chord) is a `pointermove`
            // carrying that button, not a `pointerdown`; the compatibility `mousedown` still fires
            // (Pointer Events "chorded button interactions").
            let chorded = touch.is_none() && m.buttons & !m.button.mask() != 0;
            if touch.is_none() && !chorded {
                let mut c = page.mouse_capture.get();
                c.buttons_down = true;
                page.mouse_capture.set(c);
                let is_object = page.dom.borrow().element(target).is_ok_and(|e| e.is_html() && &*e.name.local == "object");
                page.mouse_object_target.set(is_object.then_some(target));
            }
            // Any button's press activates `:active`, as in Chrome (WPT css/selectors
            // `active-observable`: right and middle presses too).
            set_active(page, page.document(), Some(target));
            note_link_pointer_down(page, target);
            let mut press_js_ran = chorded;
            let pd = if chorded {
                fire_pointer_move(page, tkey, m, Some(m.button.dom_button()), pseudo.clone(), locked.is_some(), None, false);
                // A pointermove cannot suppress the compatibility mouse events; a canceled
                // pointerdown of the first button keeps suppressing them for the whole chord.
                !page.compat_mouse_suppressed.get()
            } else if touch.is_some() {
                true
            } else {
                let out = fire_mouse_outcome(page, tkey, EventInterface::PointerEvent, "pointerdown", m, true, pseudo.clone());
                press_js_ran |= out != InputEventOutcome::Unheard;
                out != InputEventOutcome::Canceled
            };
            // A press whose target a `pointerdown` listener removed is not part of a light dismiss
            // (Chromium records the popover under the press after the event, and the node is gone).
            if touch.is_none() && !chorded && press_js_ran && !page.dom.borrow().is_connected(target).unwrap_or(false) {
                crate::popover::light_dismiss_void(page);
            }
            let (prev_target, prev_tkey) = (target, tkey);
            let (target, tkey) = if press_js_ran { live_target(page, target, tkey) } else { (target, tkey) };
            if touch.is_none() && pd && target != prev_target {
                compat_mouse_retarget_boundary(page, prev_target, prev_tkey, target, tkey, m);
            }
            let md = if !pd {
                false
            } else {
                let out = fire_mouse_outcome(page, tkey, EventInterface::MouseEvent, "mousedown", m, true, pseudo.clone());
                press_js_ran |= out != InputEventOutcome::Unheard;
                out != InputEventOutcome::Canceled
            };
            if !chorded {
                page.compat_mouse_suppressed.set(!pd);
            }
            // A locked pointer's press has no default action (no focus, caret, drag or context menu): the page
            // gets the events, the press target is the lock target.
            if locked.is_some() && !chorded {
                note_buttons(page, m);
                page.set_button_press_target(m.button, Some(target));
                return Ok(None);
            }
            if chorded {
                // Record this button's down target for chorded click/auxclick while preserving
                // the primary press's drag/selection/pseudo state.
                page.set_button_press_target(m.button, Some(target));
                note_buttons(page, m);
                if m.button == MouseButton::Right && !page.is_disposed() {
                    if let Some(k) = key_of(page, target) {
                        let ev = mouse_event(page, EventInterface::PointerEvent, "contextmenu", m, true);
                        ev.state.borrow_mut().composed = true;
                        fire(page, k, &ev);
                    }
                }
                return Ok(None);
            }
            if on_scrollbar {
                note_buttons(page, m);
                return Ok(None);
            }
            page.set_button_press_target(m.button, Some(target));
            remember_press(page, target);
            page.pressed_pseudo.set(pseudo.clone());
            note_buttons(page, m);
            if m.button == MouseButton::Left && pd && md {
                menu_open_on_press(page, target);
            }
            // pyro: a press on a `::scroll-marker` or `::scroll-button()` (the mousedown went to its
            // originating element) takes the focus by its own rules and selects no text; a marker
            // clears the selection.
            let marker = (m.button == MouseButton::Left && pd && md)
                .then(|| page.layout().scroll_marker_group_at(&page.dom.borrow(), (m.x, m.y)))
                .flatten();
            let marker_press = marker.is_some();
            let pseudo_focused = m.button == MouseButton::Left && pd && md && scroll_pseudo_press_focus(page, m, target, marker);
            if marker_press {
                crate::editing::clear_selection(page);
            }
            let place_caret = m.button == MouseButton::Left && pd && md && !marker_press;
            // A middle or secondary press moves the caret in editable content too (Chrome), without starting a
            // selection drag, and with Shift extends the selection; on a link Shift does not extend.
            let caret_only = matches!(m.button, MouseButton::Middle | MouseButton::Right) && pd && md;
            // A canceled mousedown prevents dragging, as in Chrome.
            // The drag source is what is under the press point once the `mousedown` listeners ran
            // (Blink hit-tests the press position when the drag starts, not the event's target): a
            // listener that moves the pressed node out of its draggable ancestor leaves the ancestor
            // the source (WPT html/editing/dnd/platform/mousedown-move-inner-when-dragging-*).
            let drag_hit = if press_js_ran && locked.is_none() && !page.is_disposed() {
                pointer_target(page, m.x, m.y, true).unwrap_or(target)
            } else {
                target
            };
            let source = (m.button == MouseButton::Left && pd && md)
                .then(|| drag_source(&page.dom.borrow(), drag_hit))
                .flatten();
            // A press on the text of an editing host places the caret and starts a selection
            // instead of dragging the host, or an element around it, even when that is
            // `draggable` (Chrome; a press on its border or padding still drags).
            let source = source.filter(|&s| !press_on_editable_text(page, s, drag_hit, m));
            // A press on the selected text of a text control drags that selection (Blink checks the
            // selection before any `draggable` element), whatever its own `draggable` says.
            // (A double or triple press and a shift press select, they do not drag.)
            let ctl_drag = if m.button == MouseButton::Left && pd && md && m.click_count <= 1 && !m.modifiers.shift {
                control_selection_drag(page, drag_hit, m)
            } else {
                None
            };
            let source = if m.button == MouseButton::Left && pd && md && m.click_count <= 1 && !m.modifiers.shift {
                ctl_drag
                    .or_else(|| doc_selection_drag(page, drag_hit, m.x, m.y).map(|_| drag_hit))
                    .or(source)
            } else {
                source
            };
            page.drag_candidate.set(source.map(|s| (s, m.x, m.y)));
            // Default action of mousedown: focus the nearest focusable ancestor.
            let focus_sel_gen = page.dom.borrow().control_selection_generation(target);
            if pd && md && !pseudo_focused {
                let focus_target = {
                    let layout = page.layout();
                    let dom = page.dom.borrow();
                    let mut found = None;
                    // When the hit target is inside an editing host (`contenteditable`), prefer a
                    // focusable ancestor in its own tree up to and including that editing host
                    // rather than jumping across a slot into a focusable shadow-DOM wrapper.
                    if let Some(host) = crate::editing::editing_host(&dom, target) {
                        let mut cur = Some(target);
                        while let Some(c) = cur {
                            if node_focusable(&layout, &dom, c) || dom.is_delegates_focus_host(c) {
                                found = Some(c);
                                break;
                            }
                            if c == host {
                                break;
                            }
                            cur = dom.parent_element(c).ok().flatten();
                        }
                    }
                    if found.is_none() {
                        let mut cur = Some(target);
                        while let Some(c) = cur {
                            // A host that delegates focus takes it for a press
                            // anywhere in it (its delegate, see focus()).
                            if node_focusable(&layout, &dom, c) || dom.is_delegates_focus_host(c) {
                                found = Some(c);
                                break;
                            }
                            cur = flat_parent_element(&dom, c);
                        }
                    }
                    found
                };
                match focus_target {
                    // The pointer already hit visible content. Revealing its
                    // focusable ancestor can move that content between press
                    // and release, turning the click into an ancestor click.
                    // Explicit script focus keeps its own scroll policy.
                    // Chrome's last focus type: a press that focuses an element makes it
                    // "mouse" (later script focus shows no ring); one that focuses nothing
                    // clears focus with no type, so later script focus shows the ring again
                    // (WPT css/selectors `focus-visible-script-focus-002`, `-006`, `-016`).
                    Some(f) => {
                        page.pointer_modality.set(true);
                        if f != target {
                            page.sequential_start.set(Some(target));
                        } else {
                            page.sequential_start.set(None);
                        }
                        page.sequential_start_range.borrow_mut().take();
                        page.sequential_start_column.set(None);
                        // A mouse focus is a click, not interest (`interest::focus_changed`).
                        crate::interest::pointer_focus(page, |page| focus_element_with_options(page, f, true))
                    }
                    None => {
                        // Match Blink's `Document::ClearFocusedElement` early return when nothing is
                        // focused: a pointer press on non-focusable content only clears pointer
                        // modality when it actually clears a focused element.
                        if page.dom.borrow().focused(page.document()).ok().flatten().is_some() {
                            page.pointer_modality.set(false);
                        }
                        // The press makes this document's frame the focused one (Chrome's
                        // `FocusController::SetFocusedFrame` on mouse down): blur descendant
                        // frames deepest-first via `request_focus` before clearing this
                        // document's own `activeElement` in `focus_window_with_transition`
                        // (so `focusout` in a nested iframe still sees the outer iframe as
                        // `activeElement`: WPT focus/activeelement-after-nested-loses-focus).
                        if !page.is_disposed() {
                            if let Some(token) = request_focus(page, FocusTarget::Window, true) {
                                focus_window_with_transition(page, &token);
                            }
                        }
                        // HTML "sequential focus navigation starting point": a press on content
                        // that cannot take focus moves it there, so Tab goes on from the clicked
                        // node (after the blur, whose own starting point it replaces).
                        page.sequential_start.set(Some(target));
                        page.sequential_start_range.borrow_mut().take();
                        page.sequential_start_column.set(None);
                    }
                }
            }
            // A press on a customizable select's button opens or closes its picker; one on an
            // option of a list box picks it.
            if pd && md && m.button == MouseButton::Left && !page.is_disposed() {
                let opened = crate::popover::select_picker_mousedown(page, target, pseudo.clone());
                page.opened_select_on_down.set(opened.map(|s| (s, m.x, m.y)));
                listbox_option_mousedown(page, target, touch.is_some());
            }
            // Chromium on Linux and macOS opens the context menu on the
            // press, whether or not the page canceled it (Windows waits for
            // the release); the release still fires `mouseup` and `auxclick`.
            if m.button == MouseButton::Right && !page.is_disposed() {
                if let Some(k) = key_of(page, target) {
                    let ev = mouse_event(page, EventInterface::PointerEvent, "contextmenu", m, true);
                    ev.state.borrow_mut().composed = true;
                    fire(page, k, &ev);
                }
            }
            page.control_drag.set(None);
            if place_caret || caret_only {
                let extended = m.modifiers.shift && closest_link(page, target).is_none() && crate::editing::extend_on_press(page, target);
                if !extended {
                    if let Some(p) = crate::editing::caret_at_point(page, target, m.x, m.y) {
                        crate::editing::set_selection(page, p, p);
                    }
                    // A press inside a text entry control places its caret at the clicked offset
                    // regardless of `user-select` (used `user-select` is always `contain` on controls),
                    // unless it is waiting to drag an existing selection inside the control.
                    if ctl_drag.is_none() && page.dom.borrow().control_selection_generation(target) == focus_sel_gen {
                        if let Some(off) = collapse_control_caret_at_point(page, target, m.x, m.y) {
                            if place_caret && source.is_none() && m.button == MouseButton::Left && m.click_count <= 1 {
                                page.control_drag.set(Some((target, off)));
                            }
                        }
                    } else if ctl_drag.is_some() && page.dom.borrow().control_selection_generation(target) != focus_sel_gen {
                        page.drag_candidate.set(None);
                    }
                }
            }
            if place_caret {
                range_press(page, target, m);
                number_spin_press(page, target, m);
                resize_drag_press(page, target, m);
            }
            page.text_drag.set(None);
            if place_caret && source.is_none() {
                text_select_press(page, target, m);
                // `text_select_press` skips editable content so plain clicks keep `caret_on_press`,
                // but dragging inside a `contenteditable` host still extends a selection from the
                // press point (WPT shadow-dom/focus/click-focus-slot-ancestor.html).
                if page.text_drag.get().is_none() {
                    if let Some(anchor) = crate::editing::caret_at_point(page, target, m.x, m.y) {
                        let (parent, index) = {
                            let dom = page.dom.borrow();
                            let parent = dom.parent_element(anchor.0).ok().flatten();
                            let index = parent
                                .and_then(|p| dom.children(p).ok().and_then(|mut c| c.position(|n| n == anchor.0)))
                                .unwrap_or(0) as u32;
                            (parent, index)
                        };
                        page.text_drag.set(Some(TextDrag { anchor, parent, index, started: false }));
                    }
                }
            }
            // A double press selects a word, a triple one a line or block.
            if place_caret && source.is_none() && m.click_count >= 2 && !page.is_disposed() {
                crate::edit_commands::multi_click(page, target, m.x, m.y, m.click_count);
            }
        }
        MouseKind::Released => {
            note_buttons(page, m);
            if m.button == MouseButton::Left {
                range_release(page);
                page.resize_drag.borrow_mut().take();
                page.control_drag.set(None);
            }
            // A press on selected document or text-control text that did not become a drag is a
            // click in it: the selection collapses to the caret there (it waited at the press).
            if let Some((src, x0, y0)) = page.drag_candidate.take() {
                let plain = drag_source(&page.dom.borrow(), src).is_none();
                if !page.is_disposed() {
                    if control_selection_drag(page, src, &MouseInput { x: x0, y: y0, ..m.clone() }).is_some() {
                        collapse_control_caret_at_point(page, src, x0, y0);
                    } else if plain && doc_selection_drag(page, src, x0, y0).is_some() {
                        text_select_press(page, src, &MouseInput { x: x0, y: y0, ..m.clone() });
                    }
                }
            }
            page.text_drag.set(None);
            // A release while another button stays down is a `pointermove` carrying the released
            // button: no `pointerup`, the pointer capture stays, and the click goes with the last
            // release.
            let chorded = touch.is_none() && m.buttons & !m.button.mask() != 0;
            if !chorded {
                set_active(page, page.document(), None);
                if touch.is_none() {
                    page.mouse_object_target.set(None);
                }
            }
            let mut release_js_ran = chorded;
            if chorded {
                fire_pointer_move(page, tkey, m, Some(m.button.dom_button()), pseudo.clone(), locked.is_some(), None, false);
            } else if touch.is_none() {
                let out = fire_mouse_outcome(page, tkey, EventInterface::PointerEvent, "pointerup", m, true, pseudo.clone());
                release_js_ran |= out != InputEventOutcome::Unheard;
                // Implicit release right after pointerup: lostpointercapture
                // before the compatibility mouseup and the click.
                let mut c = page.mouse_capture.get();
                c.pending = None;
                c.buttons_down = m.buttons != 0;
                page.mouse_capture.set(c);
                crate::pointer_capture::process_pending_capture(page, m);
            }
            let (prev_target, prev_tkey) = (target, tkey);
            let (target, tkey) = if release_js_ran { live_target(page, target, tkey) } else { (target, tkey) };
            if touch.is_none() && !chorded && !page.compat_mouse_suppressed.get() && target != prev_target {
                compat_mouse_retarget_boundary(page, prev_target, prev_tkey, target, tkey, m);
            }
            let refresh_pseudo = |cur_target: NodeId, cur_pseudo: Option<pyro_dom::geometry::GeneratedHit>| {
                if cur_pseudo.is_some() && captured.is_none() && locked.is_none() {
                    let dom = page.dom.borrow();
                    let key = pyro_dom::snapshot::render_key(cur_target);
                    page.layout().synced_geometry_source(&dom).and_then(|g| g.generated_hit(key, m.x, m.y))
                } else {
                    cur_pseudo
                }
            };
            let pseudo = if release_js_ran { refresh_pseudo(target, pseudo) } else { pseudo };
            // Only a canceled pointerdown holds back the mouseup (an app's
            // pointerup handler that calls preventDefault does not).
            // (No mouseup, no mouseup default handling: nor a pick.)
            let suppressed = if chorded { page.compat_mouse_suppressed.get() } else { page.compat_mouse_suppressed.replace(false) };
            let mut mouseup_js_ran = false;
            let mouseup_ok = if suppressed {
                false
            } else {
                let out = fire_mouse_outcome(page, tkey, EventInterface::MouseEvent, "mouseup", m, true, pseudo.clone());
                mouseup_js_ran = out != InputEventOutcome::Unheard;
                release_js_ran |= mouseup_js_ran;
                out != InputEventOutcome::Canceled
            };
            let pseudo = if mouseup_js_ran { refresh_pseudo(target, pseudo) } else { pseudo };
            // Light dismiss runs once `mouseup` was dispatched, before the click (Chromium; WPT
            // popovers light-dismiss-event-ordering), whatever the listeners did to the event.
            if m.button != MouseButton::Right && locked.is_none() {
                let (target, _) = if release_js_ran { live_target(page, target, tkey) } else { (target, tkey) };
                let dismiss_target = touch_capture.unwrap_or(target);
                crate::popover::light_dismiss(page, dismiss_target, m.x, m.y, false);
            }
            let opened_on_down = page.opened_select_on_down.take();
            // A release on an option of a customizable select's open picker picks it (unless this
            // press just opened the picker and the pointer never moved onto an option).
            if mouseup_ok && m.button == MouseButton::Left && !page.is_disposed() {
                select_picker_option_release(page, target, opened_on_down.map(|(s, _, _)| s));
                crate::combobox::option_release(page, target);
            }
            let pressed = page.take_button_press_target(m.button);
            let pressed_pseudo = if chorded { None } else { page.pressed_pseudo.take() };
            // click targets the common ancestor of press and release targets;
            // under capture, the capture target (as in Chrome).
            let click_cap = captured.or(touch_capture);
            let menu_drag_target = if click_cap.is_none() && mouseup_ok && m.button == MouseButton::Left {
                menu_drag_pick_target(&page.dom.borrow(), pressed, target)
            } else {
                None
            };
            if menu_drag_target.is_none() && pressed.is_some_and(|p| p != target) {
                clear_menu_opened_on_down();
            }
            let click_target = if let Some(mt) = menu_drag_target {
                Some(mt)
            } else {
                match pressed {
                    Some(_) if click_cap.is_some() => click_cap,
                    Some(p) if p == target => Some(target),
                    Some(p) => common_ancestor(&page.dom.borrow(), p, target),
                    None => None,
                }
            };
            // No click (nor dblclick) at a disabled form control; one inside it stops below the
            // control (`dispatch_click`, `fire_mouse`). An auxclick (another button) goes to it.
            let aux = !matches!(m.button, MouseButton::Left | MouseButton::None);
            let click_target = click_target.filter(|&ct| aux || disabled_control_of(page, ct) != Some(ct));
            if let Some(ct) = click_target {
                let name = match m.button {
                    MouseButton::Left | MouseButton::None => "click",
                    _ => "auxclick",
                };
                let ev = mouse_event(page, EventInterface::PointerEvent, name, m, true);
                let click_pseudo = if pressed == Some(ct) && ct == target {
                    pressed_pseudo.and_then(|p| p.common(pseudo.clone()?))
                } else { None };
                ev.fields.borrow_mut().pseudo_hit = click_pseudo.clone().map(|p| (tkey, p));
                ev.state.borrow_mut().composed = true;
                if let Some(id) = touch {
                    let mut f = ev.fields.borrow_mut();
                    f.pointer_id = id;
                    f.pointer_type = "touch".into();
                    f.is_primary = false;
                }
                // pyro: a click on an enabled `::scroll-button()` (hit on release, on the element
                // the click targets) scrolls that element by a page in the button's direction,
                // unless canceled, instead of any other activation behavior (CSS Overflow 5 § 2.2).
                // A disabled one does nothing: the click activates what it would without it.
                let interest_btn = (click_pseudo == Some(pyro_dom::geometry::GeneratedHit::InterestButton)
                    || (touch.is_some()
                        && pseudo == Some(pyro_dom::geometry::GeneratedHit::InterestButton)))
                    && name == "click"
                    && ct == target;
                let button = scroll_button
                    .filter(|&(_, enabled)| enabled && name == "click" && ct == target)
                    .map(|(delta, _)| (target, delta));
                let proceed = dispatch_click(page, ct, &ev, button.is_some() || interest_btn);
                // pyro: an uncanceled click on a `::scroll-marker` scrolls to its target.
                if proceed && name == "click" && !page.is_disposed() {
                    if interest_btn {
                        crate::interest::touch_tap_interest_button(page, target);
                    }
                    let moved = match button {
                        Some((origin, delta)) => {
                            page.layout.borrow_mut().activate_scroll_button(&page.dom.borrow(), origin, delta)
                        }
                        None => {
                            let marker_target = page.layout().scroll_marker_target_at(&page.dom.borrow(), (m.x, m.y));
                            if let Some((container, Some(col_idx))) = marker_target {
                                if page.dom.borrow().focused(page.document()).ok().flatten().is_none() {
                                    page.sequential_start.set(None);
                                    page.sequential_start_column.set(Some((container, col_idx)));
                                }
                            }
                            page.layout.borrow_mut().activate_scroll_marker_at(&page.dom.borrow(), (m.x, m.y))
                        }
                    };
                    for scrolled in moved {
                        let node = match scrolled {
                            pyro_dom::layout::ScrollTarget::Viewport => None,
                            pyro_dom::layout::ScrollTarget::Container(node) => Some(node),
                        };
                        crate::layout_api::fire_scroll(page, node);
                    }
                }
                if name == "click" && m.click_count == 2 {
                    if let Some(k) = key_of(page, ct) {
                        fire_mouse(page, k, EventInterface::MouseEvent, "dblclick", m, true, click_pseudo);
                    }
                }
            }
            // Releasing capture can expose another hit target without a DOM
            // mutation, so the ordinary after-task dirty check may skip it.
            if captured.is_some() {
                update_hover_after_task(page);
            }
        }
        MouseKind::Wheel => {
            // Default action of an uncanceled wheel (frame/user_input.zig:
            // 571-615): each axis scrolls the nearest container that can still
            // move, else the viewport, then `scroll` fires as a task.
            let doc = page.document();
            let ev = mouse_event(page, EventInterface::WheelEvent, "wheel", m, true);
            {
                let mut f = ev.fields.borrow_mut();
                f.related_target = Some(tkey);
                f.pseudo_hit = pseudo.map(|hit| (tkey, hit));
            }
            ev.state.borrow_mut().composed = true;
            if !crate::target::fire(page, tkey, &ev)
                || page.is_disposed()
                || page.document() != doc
            {
                return Ok(None);
            }
            let (moved, rem_x, rem_y) =
                page.layout.borrow_mut().wheel_scroll_at_status(&page.dom.borrow(), target, (m.x, m.y), m.delta_x, m.delta_y);
            fire_wheel_scrolls(page, moved);
            if let Some(rem) = wheel_remainder {
                *rem = (rem_x, rem_y);
            }
        }
    }
    Ok(None)
}

// ----- touch ---------------------------------------------------------------------
//
// CDP `Input.dispatchTouchEvent`, checked against headless Chrome 156 driven
// by Playwright 1.59.1 (`hasTouch` + `tap()`, and raw touch sequences): per
// changed touch, pointer events of pointerType "touch" (implicit capture
// included), then trusted TouchEvents; a tap then fires the compatibility
// mouse events and a click.

/// Chrome's touch slop (`max_touch_move_in_pixels_for_click`), CSS px: a
/// single touch that stays within it is a tap and gets no touchmove; one that
/// leaves it starts a scroll unless the touchmove is canceled.
const TOUCH_SLOP: f64 = 8.0;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum TouchKind {
    Start,
    Move,
    End,
    Cancel,
}

/// One CDP touch point, in the document's viewport coordinates.
#[derive(Clone, Debug)]
pub struct TouchInput {
    pub id: i64,
    pub x: f64,
    pub y: f64,
    pub radius_x: f64,
    pub radius_y: f64,
    pub rotation_angle: f64,
    pub force: f64,
}

struct ActiveTouch {
    input: TouchInput,
    pointer_id: i32,
    primary: bool,
    /// The touchstart target: the touch's events go there for the whole
    /// sequence (implicit pointer capture).
    target: NodeId,
    /// The node the touch is "over" for boundary events: the touchstart target until pointer
    /// capture moves it to the capturing node (and back when the capture is lost).
    over: std::cell::Cell<NodeId>,
    over_removals: std::cell::Cell<u64>,
    over_chain: std::cell::RefCell<Vec<NodeId>>,
    /// Per-touch `touch-action` chain for multi-finger gesture checks (`pinch-zoom`).
    pan_chain: Vec<(NodeId, u8)>,
    /// A scroll took the touch over: no more pointer events for it.
    pointer_cancelled: bool,
}

/// A page's touch input state across `dispatch_touch` calls: the touches
/// down, and whether the sequence (first press to last release) is a tap.
#[derive(Default)]
pub struct TouchSequence {
    doc: Option<NodeId>,
    active: Vec<ActiveTouch>,
    /// More than one touch was down at once.
    multi: bool,
    start: (f64, f64),
    left_slop: bool,
    /// A scroll took over: later touch events are not cancelable.
    scrolling: bool,
    /// touchstart or touchend was canceled: no tap.
    no_tap: bool,
    /// pointerdown was canceled: the tap fires no compatibility mouse events.
    mouse_suppressed: bool,
    next_pointer_id: i32,
    /// Previous completed tap `(time, x, y, click_count)` for touch double-tap (`dblclick`).
    last_tap: Option<(std::time::Instant, f64, f64, u32)>,
    /// The first touch's target and its flat-tree ancestors with the scroll directions each one's
    /// own `touch-action` denies, read when it came down: later changes of the style do not
    /// matter (WPT pointerevents `pointerevent_touch-action-modified_touch`). Empty when none
    /// denies a pan (the usual `auto`).
    pan_chain: Vec<(NodeId, u8)>,
    /// The sequence's first move out of the slop region did not pan (`touch-action` denied its
    /// direction): Chrome decides this once, at the gesture's start, so later moves in another
    /// direction do not start one (WPT pointerevents `touch-action-with-swipe-dir-change`).
    no_pan: bool,
    /// The pan that scrolls for the sequence's single touch, once it began.
    pan: Option<TouchPan>,
}

/// A touch pan (Chrome's gesture scroll): the finger's last position, the scroller each axis
/// latched to, the scrollers that moved, and the recent finger positions a fling starts from.
#[derive(Default)]
struct TouchPan {
    last: (f64, f64),
    /// Per axis (x, y): `Some(Some(box))` latched to a box that took the scroll, `Some(None)` to
    /// a chain end that contains the overscroll; `None`: nothing took it yet, so it still chains.
    latch: [Option<Option<pyro_dom::layout::ScrollTarget>>; 2],
    scrolled: Vec<pyro_dom::layout::ScrollTarget>,
    samples: Vec<(std::time::Instant, f64, f64)>,
}

impl TouchSequence {
    /// Whether any touch is down (a new sequence starts with the next press).
    pub fn is_active(&self) -> bool {
        !self.active.is_empty()
    }

    /// The ids of the touches down.
    pub fn ids(&self) -> Vec<i64> {
        self.active.iter().map(|t| t.input.id).collect()
    }

    pub fn has(&self, id: i64) -> bool {
        self.active.iter().any(|t| t.input.id == id)
    }

    /// Forgets the touches down (their document went away).
    pub fn clear(&mut self) {
        self.reset();
    }

    fn reset(&mut self) {
        let next = self.next_pointer_id;
        let last_tap = self.last_tap;
        *self = TouchSequence { next_pointer_id: next, last_tap, ..Default::default() };
    }
}

/// Pointer fields of one touch pointer event.
struct PointerState {
    x: f64,
    y: f64,
    button: i16,
    buttons: u16,
    width: f64,
    height: f64,
    pressure: f64,
    /// `movementX/Y` of a pointermove: the move since the touch's previous position.
    movement: (f64, f64),
}

impl PointerState {
    /// Down and enter: the touch's contact geometry.
    fn pressed(t: &TouchInput) -> Self {
        PointerState {
            x: t.x,
            y: t.y,
            button: 0,
            buttons: 1,
            width: 2.0 * t.radius_x,
            height: 2.0 * t.radius_y,
            pressure: t.force,
            movement: (0.0, 0.0),
        }
    }
    fn moved(t: &TouchInput, movement: (f64, f64)) -> Self {
        PointerState { button: -1, movement, ..Self::pressed(t) }
    }
    /// Up and what follows it: Chrome reports a 1x1 contact without pressure.
    fn released(t: &TouchInput) -> Self {
        PointerState { x: t.x, y: t.y, button: 0, buttons: 0, width: 1.0, height: 1.0, pressure: 0.0, movement: (0.0, 0.0) }
    }
    /// touchCancel's pointercancel keeps the contact size.
    fn cancelled(t: &TouchInput) -> Self {
        PointerState { button: -1, buttons: 0, pressure: 0.0, ..Self::pressed(t) }
    }
    /// A scroll's pointercancel carries no position (Chrome: 0,0, 1x1).
    fn scrolled() -> Self {
        PointerState { x: 0.0, y: 0.0, button: 0, buttons: 0, width: 1.0, height: 1.0, pressure: 0.0, movement: (0.0, 0.0) }
    }
}

fn touch_pointer_event(
    page: &Rc<PageDom>,
    ty: &str,
    t: &ActiveTouch,
    p: &PointerState,
    modifiers: Modifiers,
    related: Option<TargetKey>,
) -> EventData {
    let boundary = matches!(ty, "pointerenter" | "pointerleave");
    let cancelable = !boundary && !matches!(ty, "pointercancel" | "pointerrawupdate" | "gotpointercapture" | "lostpointercapture");
    let ev = EventCore::trusted(page, EventInterface::PointerEvent, ty, !boundary, cancelable);
    {
        let mut f = ev.fields.borrow_mut();
        f.client_x = p.x;
        f.client_y = p.y;
        f.screen_x = p.x;
        f.screen_y = p.y;
        f.button = p.button;
        f.buttons = p.buttons;
        f.ctrl_key = modifiers.ctrl;
        f.shift_key = modifiers.shift;
        f.alt_key = modifiers.alt;
        f.meta_key = modifiers.meta;
        f.pointer_id = t.pointer_id;
        f.pointer_type = "touch".into();
        f.is_primary = t.primary;
        f.width = p.width;
        f.height = p.height;
        f.pressure = p.pressure;
        if matches!(ty, "pointermove" | "pointerrawupdate") {
            (f.movement_x, f.movement_y) = p.movement;
        }
        f.related_target = related;
    }
    ev
}

fn fire_touch_pointer(page: &Rc<PageDom>, ty: &str, t: &ActiveTouch, p: &PointerState, modifiers: Modifiers) -> bool {
    fire_touch_pointer_at(page, t.target, ty, t, p, modifiers)
}

fn fire_touch_pointer_at(page: &Rc<PageDom>, node: NodeId, ty: &str, t: &ActiveTouch, p: &PointerState, modifiers: Modifiers) -> bool {
    match key_of(page, node) {
        Some(key) => fire(page, key, &touch_pointer_event(page, ty, t, p, modifiers, None)),
        None => true,
    }
}

/// Where the touch's pointermove, pointerup and pointercancel go: its pointer capture target
/// (the touchstart target while implicit capture is pending); without capture (script released
/// it, or the target left the document) the element under the touch, else the touchstart target.
fn fire_touch_pointer_routed(page: &Rc<PageDom>, ty: &str, t: &ActiveTouch, p: &PointerState, modifiers: Modifiers) -> bool {
    let node = match crate::pointer_capture::touch_capture(page, t.pointer_id) {
        Some(c) if c.current.is_some() => c.current,
        Some(c) if c.pending.is_some() => Some(t.target),
        _ => None,
    };
    let node = node.or_else(|| pointer_target(page, t.input.x, t.input.y, true)).unwrap_or(t.target);
    fire_touch_pointer_at(page, node, ty, t, p, modifiers)
}

/// "Process pending pointer capture" before the touch's next pointer event: lostpointercapture
/// at the old capture target, then gotpointercapture at the new one (the implicit one after
/// pointerdown, or what script set).
fn capture(page: &Rc<PageDom>, t: &ActiveTouch, p: &PointerState, modifiers: Modifiers) {
    let (lost, got) = crate::pointer_capture::touch_process_pending(page, t.pointer_id);
    if let Some(node) = lost {
        fire_touch_pointer_at(page, node, "lostpointercapture", t, p, modifiers);
        // The touch is over whatever is under it again.
        if got.is_none() {
            let under = pointer_target(page, t.input.x, t.input.y, true).unwrap_or(t.target);
            touch_hover(page, t, p, modifiers, under);
        }
    }
    if let Some(node) = got {
        // The capturing node is entered before it hears `gotpointercapture`.
        touch_hover(page, t, p, modifiers, node);
        fire_touch_pointer_at(page, node, "gotpointercapture", t, p, modifiers);
    } else if lost.is_none() && crate::pointer_capture::touch_capture(page, t.pointer_id).is_none() {
        let under = pointer_target(page, t.input.x, t.input.y, true).unwrap_or(t.target);
        touch_hover(page, t, p, modifiers, under);
    }
}

fn touch_from_live_and_chain(page: &Rc<PageDom>, t: &ActiveTouch, from: NodeId) -> (u64, bool, Vec<NodeId>) {
    let (now_removals, from_connected) = {
        let dom = page.dom.borrow();
        (dom.removal_count(), dom.is_connected(from).unwrap_or(false))
    };
    let prev_removals = t.over_removals.get();
    let removed = (now_removals != prev_removals)
        .then(|| page.dom.borrow().nodes_removed_since(prev_removals))
        .flatten();
    let from_reappended = removed.as_ref().is_some_and(|r| r.contains(&from));
    let from_live = from_connected && !from_reappended && !hover_chain(page, from).is_empty();
    let from_chain = if from_live {
        hover_chain(page, from)
    } else {
        let dom = page.dom.borrow();
        let mut chain = t.over_chain.borrow().clone();
        chain.retain(|&n| {
            dom.is_connected(n).unwrap_or(false)
                && n != from
                && removed.as_ref().is_none_or(|r| !r.contains(&n))
        });
        chain
    };
    (now_removals, from_live, from_chain)
}

/// Boundary events of touch `t` moving from the node it is over to `to` (out and leave inner to
/// outer, then over and enter outer to inner), as the mouse's `dispatch_boundary_events`.
fn touch_hover(page: &Rc<PageDom>, t: &ActiveTouch, p: &PointerState, modifiers: Modifiers, to: NodeId) {
    let from = t.over.get();
    if !page.dom.borrow().is_connected(to).unwrap_or(false) {
        return;
    }
    let (now_removals, from_live, from_chain) = touch_from_live_and_chain(page, t, from);
    if from == to && from_live {
        return;
    }
    t.over.set(to);
    t.over_removals.set(now_removals);
    let to_chain = hover_chain(page, to);
    *t.over_chain.borrow_mut() = to_chain.clone();
    let (left, entered) = boundary_chains(from_chain, to_chain);
    let (from_key, to_key) = (key_of(page, from), key_of(page, to));
    if from_live {
        if let Some(k) = from_key {
            fire(page, k, &touch_pointer_event(page, "pointerout", t, p, modifiers, to_key));
        }
    }
    for n in left {
        if let Some(k) = key_of(page, n) {
            fire(page, k, &touch_pointer_event(page, "pointerleave", t, p, modifiers, to_key));
        }
    }
    if let Some(k) = to_key {
        let rel = if from_live { from_key } else { None };
        fire(page, k, &touch_pointer_event(page, "pointerover", t, p, modifiers, rel));
    }
    for n in entered.into_iter().rev() {
        if let Some(k) = key_of(page, n) {
            let rel = if from_live { from_key } else { None };
            fire(page, k, &touch_pointer_event(page, "pointerenter", t, p, modifiers, rel));
        }
    }
}

/// pointerover and pointerenter (outer to inner) for a touch coming down.
fn touch_enter(page: &Rc<PageDom>, t: &ActiveTouch, p: &PointerState, modifiers: Modifiers) {
    t.over_removals.set(page.dom.borrow().removal_count());
    let chain = hover_chain(page, t.target);
    *t.over_chain.borrow_mut() = chain.clone();
    fire_touch_pointer(page, "pointerover", t, p, modifiers);
    for n in chain.into_iter().rev() {
        if let Some(k) = key_of(page, n) {
            fire(page, k, &touch_pointer_event(page, "pointerenter", t, p, modifiers, None));
        }
    }
}

/// `last` (pointerup or pointercancel), then lostpointercapture,
/// pointerout and pointerleave (inner to outer) for a touch going away.
fn touch_leave(page: &Rc<PageDom>, last: &str, t: &mut ActiveTouch, p: &PointerState, modifiers: Modifiers) {
    if last == "pointerup"
        && crate::pointer_capture::touch_capture(page, t.pointer_id)
            .is_some_and(|c| !c.pending_explicit && !c.current_explicit)
    {
        crate::pointer_capture::touch_release_pending(page, t.pointer_id);
    }
    capture(page, t, p, modifiers);
    if last == "pointerup"
        && crate::pointer_capture::touch_capture(page, t.pointer_id)
            .is_none_or(|c| c.current.is_none() && c.pending.is_none())
    {
        if let Some(under) = pointer_target(page, t.input.x, t.input.y, true) {
            touch_hover(page, t, p, modifiers, under);
        }
    }
    fire_touch_pointer_routed(page, last, t, p, modifiers);
    // The implicit release: no capture is pending after the last event of the touch.
    if let Some(node) = crate::pointer_capture::touch_release_pending(page, t.pointer_id) {
        fire_touch_pointer_at(page, node, "lostpointercapture", t, p, modifiers);
    }
    crate::pointer_capture::touch_capture_end(page, t.pointer_id);
    let over = t.over.get();
    let (_, over_live, leave_chain) = touch_from_live_and_chain(page, t, over);
    if over_live {
        fire_touch_pointer_at(page, over, "pointerout", t, p, modifiers);
    }
    for n in leave_chain {
        if let Some(k) = key_of(page, n) {
            fire(page, k, &touch_pointer_event(page, "pointerleave", t, p, modifiers, None));
        }
    }
}

fn touch_point(page: &PageDom, t: &ActiveTouch) -> crate::event::TouchPoint {
    crate::event::TouchPoint {
        identifier: t.input.id,
        target: key_of(page, t.target),
        client_x: t.input.x,
        client_y: t.input.y,
        screen_x: t.input.x,
        screen_y: t.input.y,
        page_x: t.input.x + page.layout.borrow().scroll_x() as f64,
        page_y: t.input.y + page.layout.borrow().scroll_y() as f64,
        radius_x: t.input.radius_x,
        radius_y: t.input.radius_y,
        rotation_angle: t.input.rotation_angle,
        force: t.input.force,
    }
}

/// Fires `ty` at `target` with `changed` and the touches down (`active`).
/// Returns false if it was canceled.
fn fire_touch_event(
    page: &Rc<PageDom>,
    ty: &str,
    target: NodeId,
    active: &[ActiveTouch],
    changed: &[&ActiveTouch],
    cancelable: bool,
    modifiers: Modifiers,
) -> bool {
    let Some(key) = key_of(page, target) else { return true };
    let ev = EventCore::trusted(page, EventInterface::TouchEvent, ty, true, cancelable);
    {
        let mut f = ev.fields.borrow_mut();
        f.ctrl_key = modifiers.ctrl;
        f.shift_key = modifiers.shift;
        f.alt_key = modifiers.alt;
        f.meta_key = modifiers.meta;
        f.touch = Some(Rc::new(crate::event::TouchLists {
            touches: active.iter().map(|t| touch_point(page, t)).collect(),
            target_touches: active.iter().filter(|t| t.target == target).map(|t| touch_point(page, t)).collect(),
            changed_touches: changed.iter().map(|t| touch_point(page, t)).collect(),
        }));
    }
    fire(page, key, &ev)
}

/// `target` and its flat-tree ancestors (the root last), each with the scroll directions its own
/// `touch-action` denies; empty when none denies any (every pan is allowed, nothing to check).
fn touch_pan_chain(page: &PageDom, target: NodeId) -> Vec<(NodeId, u8)> {
    let layout = page.layout();
    let dom = page.dom.borrow();
    let mut chain = Vec::new();
    let mut cur = Some(target);
    while let Some(el) = cur {
        // Pointer Events 3: `touch-action` does not apply to non-replaced inline elements,
        // table rows, row groups, table columns, or column groups.
        let display = layout.computed_style_value(&dom, el, "display");
        let replaced = dom.element(el).is_ok_and(|e| {
            matches!(
                &*e.name.local,
                "img" | "video" | "canvas" | "iframe" | "embed" | "object" | "audio" | "input" | "textarea" | "select" | "svg"
            )
        });
        let ignored = (display == "inline" && !replaced)
            || matches!(display.as_str(), "table-row" | "table-row-group" | "table-header-group" | "table-footer-group" | "table-column" | "table-column-group");
        let denied = if ignored { 0 } else { layout.style().computed(&dom, el).map_or(0, |c| c.pan_denied) };
        chain.push((el, denied));
        cur = flat_parent_element(&dom, el);
    }
    if chain.iter().all(|&(_, denied)| denied == 0) {
        chain.clear();
    }
    chain
}

/// The scroll directions (`TOUCH_PAN_*`) `touch-action` denies a pan that scrolls `scroller` (`None`:
/// the viewport): the intersection of the values from the touch target up to and including that
/// scroll container. The ones above it do not count: a scroll container re-enables panning along
/// its own axes inside an ancestor's `touch-action: none` (Pointer Events 3, "determining
/// supported direct manipulation behavior"; WPT `touch-action-single-axis`).
fn touch_pan_denied(chain: &[(NodeId, u8)], scroller: Option<NodeId>) -> u8 {
    let mut denied = 0;
    for &(node, own) in chain {
        denied |= own;
        if Some(node) == scroller {
            break;
        }
    }
    denied
}

/// The direction the content scrolls toward when the finger moves by `finger` along `axis` (0: x):
/// a finger moving right scrolls it left, one moving down scrolls it up.
fn touch_pan_direction(axis: usize, finger: f64) -> u8 {
    use pyro_dom::style::{TOUCH_PAN_DOWN, TOUCH_PAN_LEFT, TOUCH_PAN_RIGHT, TOUCH_PAN_UP};
    match (axis, finger > 0.0) {
        (0, true) => TOUCH_PAN_LEFT,
        (0, false) => TOUCH_PAN_RIGHT,
        (_, true) => TOUCH_PAN_UP,
        (_, false) => TOUCH_PAN_DOWN,
    }
}

/// Whether `touch-action` lets a finger that moved by (dx, dy) out of the slop region start a pan:
/// its dominant axis, in its direction, as the scroller it would scroll first allows it.
fn touch_pan_starts(page: &PageDom, chain: &[(NodeId, u8)], target: NodeId, dx: f64, dy: f64) -> bool {
    use pyro_dom::layout::ScrollTarget;
    if chain.is_empty() {
        return true;
    }
    let axis = if dx.abs() > dy.abs() { 0 } else { 1 };
    let axes = pyro_dom::style::ScrollAxes { x: axis == 0, y: axis == 1 };
    let scroller = match page.layout().scroll_container(&page.dom.borrow(), target, axes) {
        ScrollTarget::Container(c) => Some(c),
        ScrollTarget::Viewport => None,
    };
    (touch_pan_denied(chain, scroller) & touch_pan_direction(axis, if axis == 0 { dx } else { dy })) == 0
}

/// A fling's reach: how long the finger's release velocity goes on, in seconds (one jump, as
/// the momentum), and the velocity limit (px/s) and the least one that flings.
const FLING_SECONDS: f64 = 0.1;
const FLING_MAX_VELOCITY: f64 = 4000.0;
const FLING_MIN_VELOCITY: f64 = 100.0;

/// One step of a touch pan: the finger moved by `finger` (dx, dy), the content follows it. Each
/// axis goes to the scroller it latched to, else to the first scroll container from `start` up
/// (the viewport last) that can move that way; one at its limit chains to the next unless it
/// contains the overscroll, and the first that moves latches the axis for the rest of the
/// gesture (Chrome's scroll latching). Moves are neither snapped nor smooth; snapping is the
/// pan's end ([`finish_touch_pan`]). Queues `scroll` for each box that moved.
///
/// `chain` is the touch-action of `start` and its ancestors ([`touch_pan_chain`]): an axis moves no
/// scroller whose effective value denies the finger's direction, and a denied pan does not chain
/// to an ancestor (it would be denied there too).
fn pan_scroll(page: &Rc<PageDom>, start: NodeId, pan: &mut TouchPan, finger: (f64, f64), chain: &[(NodeId, u8)]) {
    use pyro_dom::layout::ScrollTarget;
    let mut moved: Vec<ScrollTarget> = Vec::new();
    {
        let dom = page.dom.borrow();
        let mut layout = page.layout.borrow_mut();
        // Moves `target` by `amount` along an axis (0: x), whether it moved.
        let step = |layout: &mut pyro_dom::layout::Layout, target: ScrollTarget, axis: usize, amount: i32| -> bool {
            let node = match target {
                ScrollTarget::Viewport => None,
                ScrollTarget::Container(n) => Some(n),
            };
            let cur = layout.scroll_position(node);
            let want = if axis == 0 { (cur.0.saturating_add(amount), cur.1) } else { (cur.0, cur.1.saturating_add(amount)) };
            let to = layout.clamp_scroll_position(&dom, node, want);
            let moved = layout.set_scroll_position(&dom, node, to);
            if moved {
                layout.note_scroll_direction(node, cur, to);
                layout.update_pan_snap(&dom, node, to);
            }
            moved
        };
        let order = if finger.1.abs() > finger.0.abs() { [(1usize, finger.1), (0usize, finger.0)] } else { [(0usize, finger.0), (1usize, finger.1)] };
        for (axis, d) in order {
            // Content follows the finger: the scroll offset moves the other way.
            let amount = -(d.round().clamp(i32::MIN as f64 + 1.0, i32::MAX as f64) as i32);
            if amount == 0 {
                continue;
            }
            let latched = pan.latch[axis];
            let direction = touch_pan_direction(axis, d);
            let allowed = |scroller: Option<NodeId>| chain.is_empty() || (touch_pan_denied(chain, scroller) & direction) == 0;
            let hit = match latched {
                Some(latched) => latched.filter(|&t| {
                    let node = match t {
                        ScrollTarget::Viewport => None,
                        ScrollTarget::Container(n) => Some(n),
                    };
                    allowed(node) && step(&mut *layout, t, axis, amount)
                }),
                None => {
                    let axes = pyro_dom::style::ScrollAxes { x: axis == 0, y: axis == 1 };
                    let mut chosen = None;
                    let mut contained = false;
                    let mut denied = false;
                    let mut cur = Some(start);
                    while let Some(el) = cur {
                        let c = match layout.scroll_container(&dom, el, axes) {
                            ScrollTarget::Container(c) => c,
                            ScrollTarget::Viewport => break,
                        };
                        if !allowed(Some(c)) {
                            denied = true;
                            break;
                        }
                        if step(&mut *layout, ScrollTarget::Container(c), axis, amount) {
                            chosen = Some(ScrollTarget::Container(c));
                            break;
                        }
                        if layout.contains_overscroll(&dom, c, axes) {
                            contained = true;
                            break;
                        }
                        cur = flat_parent_element(&dom, c);
                    }
                    if chosen.is_none() && !contained && !denied && allowed(None) && step(&mut *layout, ScrollTarget::Viewport, axis, amount) {
                        chosen = Some(ScrollTarget::Viewport);
                    }
                    if chosen.is_some() || contained {
                        pan.latch[axis] = Some(chosen);
                        // Lock the gesture to the latched scroll node so changing direction mid-swipe
                        // does not chain to a different scroller on the perpendicular axis.
                        if pan.latch[1 - axis].is_none() && chosen.is_some() {
                            pan.latch[1 - axis] = Some(chosen);
                        }
                    }
                    chosen
                }
            };
            if let Some(t) = hit {
                if !moved.contains(&t) {
                    moved.push(t);
                }
                if !pan.scrolled.contains(&t) {
                    pan.scrolled.push(t);
                }
            }
        }
    }
    // (No borrow is held here: queueing a scroll posts a task.)
    for t in moved {
        let node = match t {
            ScrollTarget::Viewport => None,
            ScrollTarget::Container(n) => Some(n),
        };
        crate::smooth_scroll::cancel(page, node);
        crate::layout_api::queue_scroll(page, node, false);
    }
}

/// The finger's release velocity (px/s) from its last positions: none when it rested before
/// lifting (a pause between the last move and the release, or one move only).
fn touch_fling_velocity(pan: &TouchPan, now: std::time::Instant) -> Option<(f64, f64)> {
    let recent: Vec<&(std::time::Instant, f64, f64)> =
        pan.samples.iter().filter(|(at, _, _)| now.saturating_duration_since(*at) <= std::time::Duration::from_millis(100)).collect();
    let (first, last) = (recent.first()?, recent.last()?);
    if now.saturating_duration_since(last.0) > std::time::Duration::from_millis(50) {
        return None;
    }
    let dt = last.0.saturating_duration_since(first.0).as_secs_f64().max(0.001);
    if recent.len() < 2 {
        return None;
    }
    let v = |a: f64, b: f64| (b - a) / dt;
    let (vx, vy) = (v(first.1, last.1), v(first.2, last.2));
    let speed = vx.hypot(vy);
    if speed < FLING_MIN_VELOCITY {
        return None;
    }
    let k = if speed > FLING_MAX_VELOCITY { FLING_MAX_VELOCITY / speed } else { 1.0 };
    Some((vx * k, vy * k))
}

/// The end of a touch pan (touchend, touchcancel): a release with velocity flings (the content
/// goes on by `FLING_SECONDS` of it, snapped ahead like a relative scroll), any other release
/// snaps where it stopped; each box the gesture moved (or the end moved) then gets `scrollend`.
fn finish_touch_pan(page: &Rc<PageDom>, pan: TouchPan, chain: &[(NodeId, u8)], fling: bool) {
    use pyro_dom::layout::ScrollTarget;
    let velocity = if fling { touch_fling_velocity(&pan, std::time::Instant::now()) } else { None };
    let mut ended: Vec<ScrollTarget> = Vec::new();
    for &t in &pan.scrolled {
        let node = match t {
            ScrollTarget::Viewport => None,
            ScrollTarget::Container(n) => Some(n),
        };
        {
            let dom = page.dom.borrow();
            let mut layout = page.layout.borrow_mut();
            layout.clear_pan_snap(node);
            let _moved = match velocity {
                Some((vx, vy)) => {
                    // Only the axes that latched to this box and are permitted by `touch-action` continue.
                    let by = |axis: usize, v: f64| {
                        let allowed = chain.is_empty()
                            || (touch_pan_denied(chain, node) & touch_pan_direction(axis, v)) == 0;
                        (pan.latch[axis] == Some(Some(t)) && allowed)
                            .then(|| (-v * FLING_SECONDS).round().clamp(i32::MIN as f64 + 1.0, i32::MAX as f64) as i32)
                    };
                    let (l, tp) = (by(0, vx), by(1, vy));
                    match node {
                        Some(el) => layout.element_scroll_by(&dom, el, l, tp),
                        None => layout.window_scroll_by(&dom, l, tp),
                    }
                }
                None => {
                    let (x, y) = layout.scroll_position(node);
                    match node {
                        Some(el) => layout.element_scroll_to(&dom, el, Some(x), Some(y)),
                        None => layout.window_scroll_to(&dom, Some(x), Some(y)),
                    }
                }
            };
        }
        ended.push(t);
    }
    for t in ended {
        let node = match t {
            ScrollTarget::Viewport => None,
            ScrollTarget::Container(n) => Some(n),
        };
        crate::smooth_scroll::cancel(page, node);
        crate::layout_api::queue_scroll(page, node, true);
    }
}

/// CDP `Input.dispatchTouchEvent` in this document. `points` are the
/// touches the command lists (ids resolved, coordinates in this document's
/// viewport): for touchStart and touchMove, new ids come down and known
/// ones move; touchEnd releases the listed ones (all when empty); touchCancel
/// cancels all. Moves fire first (one touchmove per target, listing every
/// moved touch), then presses and releases one touch at a time, as Chrome
/// does. Errors (no element under a new touch) change nothing.
pub fn dispatch_touch(
    page: &Rc<PageDom>,
    seq: &mut TouchSequence,
    kind: TouchKind,
    points: &[TouchInput],
    modifiers: Modifiers,
) -> Result<(), String> {
    // HTML activation-triggering input: touchend.
    if kind == TouchKind::End {
        page.notify_input_activation();
    }
    // A navigation since the sequence began leaves its touches behind.
    if seq.doc.is_some_and(|d| d != page.document()) {
        seq.reset();
    }
    let mut moved = Vec::new();
    let mut pressed = Vec::new();
    let mut released = Vec::new();
    match kind {
        TouchKind::Start | TouchKind::Move => {
            for p in points {
                match seq.active.iter().position(|t| t.input.id == p.id) {
                    Some(i) => {
                        let t = &seq.active[i].input;
                        if (t.x, t.y, t.radius_x, t.radius_y, t.force) != (p.x, p.y, p.radius_x, p.radius_y, p.force) {
                            moved.push((i, p.clone()));
                        }
                    }
                    None => {
                        let target =
                            pointer_target(page, p.x, p.y, true).ok_or_else(|| "no element at point".to_owned())?;
                        pressed.push((p.clone(), target));
                    }
                }
            }
        }
        TouchKind::End if points.is_empty() => released.extend(seq.active.iter().map(|t| t.input.id)),
        TouchKind::End => released.extend(points.iter().map(|p| p.id)),
        TouchKind::Cancel => {}
    }
    let pointer_moves: Vec<usize> = moved.iter().map(|(i, _)| *i).collect();
    let movements: Vec<(f64, f64)> = moved.iter().map(|(i, p)| (p.x - seq.active[*i].input.x, p.y - seq.active[*i].input.y)).collect();
    for (i, p) in moved {
        seq.active[i].input = p;
    }
    if !pointer_moves.is_empty() {
        for (&i, &movement) in pointer_moves.iter().zip(&movements) {
            let t = &mut seq.active[i];
            if t.pointer_cancelled {
                continue;
            }
            let state = PointerState::moved(&t.input, movement);
            capture(page, t, &state, modifiers);
            if crate::pointer_capture::touch_capture(page, t.pointer_id)
                .is_none_or(|c| c.pending.is_none() && c.current.is_none())
            {
                let under = pointer_target(page, t.input.x, t.input.y, true).unwrap_or(t.target);
                touch_hover(page, t, &state, modifiers, under);
            }
            if !crate::target::unheard(page, "pointerrawupdate") && crate::secure_context::secure_page(page) {
                fire_touch_pointer_routed(page, "pointerrawupdate", t, &state, modifiers);
            }
            fire_touch_pointer_routed(page, "pointermove", t, &state, modifiers);
        }
        // A single touch within the slop region is still a tap: no
        // touchmove (Chrome's touchmove slop suppression).
        let first = &seq.active[0].input;
        let (dx, dy) = (first.x - seq.start.0, first.y - seq.start.1);
        if !seq.left_slop && dx.hypot(dy) > TOUCH_SLOP {
            seq.left_slop = true;
            page.touch_long_press.set(page.touch_long_press.get().wrapping_add(1));
        }
        if seq.multi || seq.left_slop {
            let mut targets: Vec<NodeId> = Vec::new();
            for &i in &pointer_moves {
                if !targets.contains(&seq.active[i].target) {
                    targets.push(seq.active[i].target);
                }
            }
            let changed: Vec<&ActiveTouch> = pointer_moves.iter().map(|&i| &seq.active[i]).collect();
            let cancelable = !seq.scrolling;
            let mut canceled = false;
            for target in targets {
                canceled |= !fire_touch_event(page, "touchmove", target, &seq.active, &changed, cancelable, modifiers);
            }
            // An uncanceled touchmove out of the slop region starts a scroll
            // (unless touch-action forbids it), which cancels the pointer.
            let mut starts = false;
            if seq.multi && seq.left_slop && !seq.scrolling && !seq.no_pan && !canceled {
                let pinch_allowed = seq.active.iter().all(|t| {
                    (touch_pan_denied(&t.pan_chain, None) & pyro_dom::style::TOUCH_PINCH_ZOOM_DENIED) == 0
                });
                if pinch_allowed {
                    seq.scrolling = true;
                    for t in &mut seq.active {
                        if !t.pointer_cancelled {
                            t.pointer_cancelled = true;
                            touch_leave(page, "pointercancel", t, &PointerState::scrolled(), modifiers);
                        }
                    }
                } else {
                    seq.no_pan = true;
                }
            } else if !seq.multi && !seq.scrolling && !seq.no_pan && !canceled {
                starts = touch_pan_starts(page, &seq.pan_chain, seq.active[0].target, dx, dy);
                seq.no_pan = !starts;
            }
            if starts {
                seq.scrolling = true;
                seq.pan = Some(TouchPan {
                    last: seq.start,
                    samples: vec![(std::time::Instant::now(), seq.start.0, seq.start.1)],
                    ..Default::default()
                });
                let t = &mut seq.active[0];
                t.pointer_cancelled = true;
                touch_leave(page, "pointercancel", t, &PointerState::scrolled(), modifiers);
            }
            // The scroll follows the finger: by its movement since the last step (the first
            // one since the touch came down, as Chrome's gesture scroll begin carries it).
            if seq.scrolling && !seq.multi && !page.is_disposed() && seq.doc == Some(page.document()) {
                if let Some(first) = seq.active.first() {
                    let (x, y, start) = (first.input.x, first.input.y, first.target);
                    if let Some(pan) = seq.pan.as_mut() {
                        let finger = (x - pan.last.0, y - pan.last.1);
                        pan.last = (pan.last.0 + finger.0.round(), pan.last.1 + finger.1.round());
                        pan.samples.push((std::time::Instant::now(), x, y));
                        if pan.samples.len() > 8 {
                            pan.samples.remove(0);
                        }
                        pan_scroll(page, start, pan, finger, &seq.pan_chain);
                    }
                }
            }
        }
    }
    for (input, target) in pressed {
        let touch_chain = touch_pan_chain(page, target);
        if seq.active.is_empty() {
            seq.reset();
            seq.doc = Some(page.document());
            seq.start = (input.x, input.y);
            // touch-action is what it is as the touch comes down (before pointerdown's
            // listeners run).
            seq.pan_chain = touch_chain.clone();
            page.touch_long_press_fired.set(false);
        } else {
            seq.multi = true;
            page.touch_long_press.set(page.touch_long_press.get().wrapping_add(1));
        }
        if seq.next_pointer_id < 2 {
            seq.next_pointer_id = 2;
        }
        if seq.next_pointer_id == PEN_POINTER_ID {
            seq.next_pointer_id += 1;
        }
        let t = ActiveTouch {
            input,
            pointer_id: seq.next_pointer_id,
            primary: seq.active.is_empty(),
            target,
            over: std::cell::Cell::new(target),
            over_removals: std::cell::Cell::new(page.dom.borrow().removal_count()),
            over_chain: std::cell::RefCell::new(hover_chain(page, target)),
            pan_chain: touch_chain,
            pointer_cancelled: false,
        };
        seq.next_pointer_id += 1;
        let state = PointerState::pressed(&t.input);
        note_link_pointer_down(page, target);
        touch_enter(page, &t, &state, modifiers);
        // Implicit capture of the touchstart target is pending for pointerdown and subsequent events
        // (Pointer Events §4.1.3.2), after pointerover/pointerenter; script may override or release it.
        crate::pointer_capture::touch_capture_begin(page, t.pointer_id, target);
        if !fire_touch_pointer(page, "pointerdown", &t, &state, modifiers) {
            seq.mouse_suppressed = true;
        }
        if !seq.multi {
            let lp_token = page.touch_long_press.get().wrapping_add(1);
            page.touch_long_press.set(lp_token);
            if let Some(hooks) = page.hooks() {
                let weak = Rc::downgrade(page);
                let (lp_id, lp_primary, lp_x, lp_y, lp_target) =
                    (t.pointer_id, t.primary, t.input.x, t.input.y, t.target);
                hooks.post_delayed_task(
                    std::time::Duration::from_millis(500),
                    Box::new(move || {
                        let Some(page) = weak.upgrade() else { return };
                        if page.is_disposed()
                            || page.touch_long_press.get() != lp_token
                            || !page.dom.borrow().is_connected(lp_target).unwrap_or(false)
                        {
                            return;
                        }
                        page.touch_long_press_fired.set(true);
                        let is_interest_btn = {
                            let dom = page.dom.borrow();
                            let key = pyro_dom::snapshot::render_key(lp_target);
                            page.layout()
                                .synced_geometry_source(&dom)
                                .and_then(|g| g.generated_hit(key, lp_x, lp_y))
                                == Some(pyro_dom::geometry::GeneratedHit::InterestButton)
                        };
                        if is_interest_btn {
                            crate::interest::touch_tap_interest_button(&page, lp_target);
                        }
                        if let Some(k) = key_of(&page, lp_target) {
                            let ev = EventCore::trusted(&page, EventInterface::PointerEvent, "contextmenu", true, true);
                            {
                                let mut f = ev.fields.borrow_mut();
                                f.client_x = lp_x.round();
                                f.client_y = lp_y.round();
                                f.screen_x = f.client_x;
                                f.screen_y = f.client_y;
                                f.button = 0;
                                f.buttons = 0;
                                f.ctrl_key = modifiers.ctrl;
                                f.shift_key = modifiers.shift;
                                f.alt_key = modifiers.alt;
                                f.meta_key = modifiers.meta;
                                f.pointer_id = lp_id;
                                f.pointer_type = "touch".into();
                                f.is_primary = lp_primary;
                                f.width = 1.0;
                                f.height = 1.0;
                            }
                            ev.state.borrow_mut().composed = true;
                            fire(&page, k, &ev);
                        }
                    }),
                );
            }
        }
        seq.active.push(t);
        let t = seq.active.last().expect("pushed");
        if !fire_touch_event(page, "touchstart", target, &seq.active, &[t], !seq.scrolling, modifiers) {
            seq.no_tap = true;
        }
    }
    let mut tap = None;
    let mut released_touches = Vec::new();
    if !released.is_empty() || kind == TouchKind::Cancel {
        page.touch_long_press.set(page.touch_long_press.get().wrapping_add(1));
    }
    for id in released {
        let Some(i) = seq.active.iter().position(|t| t.input.id == id) else { continue };
        let mut t = seq.active.remove(i);
        let captured_up = crate::pointer_capture::touch_capture(page, t.pointer_id)
            .filter(|c| c.pending_explicit || c.current_explicit)
            .and_then(|c| c.pending.or(c.current));
        if !t.pointer_cancelled {
            let state = PointerState::released(&t.input);
            touch_leave(page, "pointerup", &mut t, &state, modifiers);
        }
        released_touches.push((t, captured_up));
    }
    if !released_touches.is_empty() {
        let mut targets: Vec<NodeId> = Vec::new();
        for (t, _) in &released_touches {
            if !targets.contains(&t.target) {
                targets.push(t.target);
            }
        }
        for target in targets {
            let changed: Vec<&ActiveTouch> = released_touches
                .iter()
                .filter(|(t, _)| t.target == target)
                .map(|(t, _)| t)
                .collect();
            if !fire_touch_event(page, "touchend", target, &seq.active, &changed, !seq.scrolling, modifiers) {
                seq.no_tap = true;
            }
        }
        let long_pressed = page.touch_long_press_fired.take();
        if seq.active.is_empty()
            && released_touches.len() == 1
            && !seq.multi
            && !seq.left_slop
            && !seq.scrolling
            && !seq.no_tap
            && !long_pressed
        {
            let (t, captured_up) = &released_touches[0];
            let now = std::time::Instant::now();
            let click_count = match seq.last_tap {
                Some((prev_t, px, py, count))
                    if now.duration_since(prev_t) <= std::time::Duration::from_millis(500)
                        && (t.input.x - px).hypot(t.input.y - py) <= TOUCH_SLOP =>
                {
                    count + 1
                }
                _ => 1,
            };
            seq.last_tap = Some((now, t.input.x, t.input.y, click_count));
            tap = Some((t.input.x, t.input.y, t.pointer_id, seq.mouse_suppressed, *captured_up, click_count));
        } else if seq.active.is_empty() {
            seq.last_tap = None;
        }
    }
    if kind == TouchKind::Cancel {
        for mut t in std::mem::take(&mut seq.active) {
            if !t.pointer_cancelled {
                let state = PointerState::cancelled(&t.input);
                touch_leave(page, "pointercancel", &mut t, &state, modifiers);
            }
            fire_touch_event(page, "touchcancel", t.target, &[], &[&t], false, modifiers);
        }
    }
    if seq.active.is_empty() {
        // The pan ends with the last touch: after touchend, a fling goes on from the release
        // (a cancel stops where it is).
        if let Some(pan) = seq.pan.take() {
            if !page.is_disposed() && seq.doc == Some(page.document()) {
                finish_touch_pan(page, pan, &seq.pan_chain, kind == TouchKind::End);
            }
        }
        seq.reset();
    }
    // A tap: Chrome's gesture tap at the release point (mousemove,
    // mousedown, mouseup, click; the mouse events not when pointerdown was
    // canceled).
    if let Some((x, y, pointer_id, suppressed, captured_up, click_count)) = tap {
        if !page.is_disposed() {
            let m = MouseInput { x, y, modifiers, ..Default::default() };
            let down = MouseInput { button: MouseButton::Left, buttons: 1, click_count, ..m.clone() };
            let up = MouseInput { buttons: 0, ..down.clone() };
            if suppressed {
                // Only the click: the release sees the press target and a
                // suppressed mouseup.
                page.set_press_target(pointer_target(page, x, y, true));
                page.compat_mouse_suppressed.set(true);
            } else {
                let _ = dispatch_mouse_inner(page, MouseKind::Moved, &m, false, Some(pointer_id), None, false, None);
                let _ = dispatch_mouse_inner(page, MouseKind::Pressed, &down, false, Some(pointer_id), None, false, None);
            }
            let _ = dispatch_mouse_inner(page, MouseKind::Released, &up, false, Some(pointer_id), captured_up, false, None);
        }
    }
    Ok(())
}

/// Flushes any pending release (`lostpointercapture`) on active touches in `page`.
pub fn flush_touch_capture_lost(
    page: &Rc<PageDom>,
    seq: &mut TouchSequence,
    points_in_doc: &[TouchInput],
    modifiers: Modifiers,
) {
    for t in &mut seq.active {
        if crate::pointer_capture::touch_capture(page, t.pointer_id)
            .is_some_and(|c| c.pending.is_none() && c.current.is_some())
        {
            let p = points_in_doc.iter().find(|p| p.id == t.input.id).unwrap_or(&t.input);
            let state = PointerState::moved(p, (0.0, 0.0));
            capture(page, t, &state, modifiers);
        }
    }
}

/// Whether any active touch in `seq` currently holds pending or active pointer capture in `page`.
pub fn touch_sequence_has_capture(page: &PageDom, seq: &TouchSequence) -> bool {
    seq.active.iter().any(|t| {
        crate::pointer_capture::touch_capture(page, t.pointer_id)
            .is_some_and(|c| c.pending.is_some() || c.current.is_some())
    })
}

/// Transitions active touches from `old_doc` to `new_doc`, dispatching cross-document boundary events
/// with origin-aware `relatedTarget` (`same_origin` exposes the node across documents; cross-origin
/// exposes the containing `<iframe>` in the ancestor document or `null`).
#[allow(clippy::too_many_arguments)]
pub fn cross_frame_touch_transition(
    old_doc: Option<&Rc<PageDom>>,
    new_doc: &Rc<PageDom>,
    seq: &mut TouchSequence,
    points_in_new: &[TouchInput],
    owner_in_old: Option<NodeId>,
    owner_in_new: Option<NodeId>,
    is_move: bool,
    modifiers: Modifiers,
) {
    seq.doc = Some(new_doc.document());
    seq.pan = None;
    seq.pan_chain.clear();
    let same_orig = old_doc.is_some_and(|od| !od.is_disposed() && crate::geometry_utils::same_origin(od, new_doc));
    for t in &mut seq.active {
        let pt = points_in_new
            .iter()
            .find(|p| p.id == t.input.id)
            .cloned()
            .unwrap_or_else(|| t.input.clone());
        let Some(new_target) = pointer_target(new_doc, pt.x, pt.y, true)
            .or_else(|| new_doc.dom.borrow().document_element(new_doc.document()).ok().flatten())
        else {
            continue;
        };
        let Some(new_key) = key_of(new_doc, new_target) else { continue };
        let old_over = t.over.get();
        let old_over_key = old_doc.filter(|od| !od.is_disposed()).and_then(|od| key_of(od, old_over));
        if let Some(od) = old_doc.filter(|od| !od.is_disposed()) {
            let old_state = PointerState::moved(&t.input, (0.0, 0.0));
            let fire_out = |ty: &str, k: TargetKey| {
                let ev = touch_pointer_event(od, ty, t, &old_state, modifiers, None);
                {
                    let mut f = ev.fields.borrow_mut();
                    if same_orig {
                        f.related_target_doc = Some((Rc::downgrade(new_doc), new_key));
                    } else {
                        f.related_target = owner_in_old.and_then(|o| key_of(od, o));
                    }
                }
                fire(od, k, &ev);
            };
            if od.dom.borrow().is_connected(old_over).unwrap_or(false) {
                if let Some(k) = old_over_key {
                    fire_out("pointerout", k);
                }
                for n in hover_chain(od, old_over) {
                    if let Some(k) = key_of(od, n) {
                        fire_out("pointerleave", k);
                    }
                }
            }
            crate::pointer_capture::touch_capture_end(od, t.pointer_id);
        }
        t.target = new_target;
        t.over.set(new_target);
        t.over_removals.set(new_doc.dom.borrow().removal_count());
        let new_chain = hover_chain(new_doc, new_target);
        *t.over_chain.borrow_mut() = new_chain.clone();
        let state = PointerState::moved(&pt, (0.0, 0.0));
        let fire_in = |ty: &str, k: TargetKey| {
            let ev = touch_pointer_event(new_doc, ty, t, &state, modifiers, None);
            {
                let mut f = ev.fields.borrow_mut();
                if same_orig {
                    if let (Some(od), Some(ok)) = (old_doc, old_over_key) {
                        f.related_target_doc = Some((Rc::downgrade(od), ok));
                    }
                } else {
                    f.related_target = owner_in_new.and_then(|o| key_of(new_doc, o));
                }
            }
            fire(new_doc, k, &ev);
        };
        fire_in("pointerover", new_key);
        for n in new_chain.into_iter().rev() {
            if let Some(k) = key_of(new_doc, n) {
                fire_in("pointerenter", k);
            }
        }
        if is_move && !t.pointer_cancelled {
            if !crate::target::unheard(new_doc, "pointerrawupdate") && crate::secure_context::secure_page(new_doc) {
                fire_touch_pointer_at(new_doc, new_target, "pointerrawupdate", t, &state, modifiers);
            }
            fire_touch_pointer_at(new_doc, new_target, "pointermove", t, &state, modifiers);
        }
        t.input = pt;
    }
}

// ----- native drag and drop ------------------------------------------------------
//
// Modelled on Blink (EventHandler::UpdateDragAndDrop / PerformDragAndDrop /
// CancelDragAndDrop) and checked against headless Chromium driven by
// Playwright 1.59.1: event order, targets, cancelability, DataTransfer modes,
// effectAllowed/dropEffect and the intercepted drag data.

/// Chrome's macOS drag threshold (Blink kDragThresholdX/Y), CSS px.
const DRAG_THRESHOLD: f64 = 3.0;
const OP_COPY: i64 = 1;
const OP_LINK: i64 = 2;
const OP_MOVE: i64 = 16;
const OP_ALL: i64 = OP_COPY | OP_LINK | OP_MOVE;

/// One string item of CDP `Input.DragData`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DragItem {
    pub mime_type: String,
    pub data: String,
    pub title: Option<String>,
    pub base_url: Option<String>,
}

/// CDP `Input.DragData` (string items only; file drags are not supported).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DragData {
    pub items: Vec<DragItem>,
    /// Copy = 1, Link = 2, Move = 16; -1 when every operation is allowed.
    pub drag_operations_mask: i64,
    /// The mask is the engine's own reading of the in-page source's DataTransfer (an engine-driven
    /// drag, as the runner's pointer actions make), not one a client sent with
    /// `Input.dispatchDragEvent`: a target of the first sees what the source left unassigned.
    pub from_source: bool,
}

/// Whether a press in `page` may still start a drag (it is on a draggable and the pointer has not
/// moved far enough yet).
pub fn drag_pending(page: &PageDom) -> bool {
    page.drag_candidate.get().is_some()
}

/// A left-button move at `m` (in `page`'s viewport) while the pointer is over another document:
/// starts the drag of `page`'s pending press if the move is past the drag threshold. The move is
/// no mouse event of `page`, only the drag's start (`pointercancel` goes to the drag source).
pub fn start_pending_drag(page: &Rc<PageDom>, m: &MouseInput) -> Option<DragData> {
    let (source, _, _) = page.drag_candidate.get()?;
    start_drag(page, source, m)
}

/// The press in `page` was released over another document: it can no longer start a drag.
pub fn clear_pending_drag(page: &PageDom) {
    page.drag_candidate.set(None);
}

/// CDP `Input.dispatchDragEvent` types.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum DragKind {
    Enter,
    Over,
    Drop,
    Cancel,
}

pub(crate) struct DragSession {
    /// The page's drag source and its DataTransfer; None for a drag entering
    /// from outside the page.
    source: Option<(NodeId, Rc<NativeTransfer>)>,
    /// Current drop target (Blink drag_target_).
    target: Option<NodeId>,
    /// Blink should_only_fire_drag_over_event_: a new target got dragenter, so
    /// the next update fires only dragover.
    only_dragover: bool,
    /// The operation the current target accepted by canceling the last
    /// dragenter/dragover.
    operation: Option<&'static str>,
}

use crate::data_transfer::{Mode, NativeTransfer};

/// Nearest ancestor-or-self that is draggable: `draggable=true`, or, unless
/// it says `draggable=false`, an `<img>` whose image has loaded (Chrome drags
/// only available images) or a link with an href. As in Blink, an image is
/// found before the link around it.
fn drag_source(dom: &Dom, target: NodeId) -> Option<NodeId> {
    let mut cur = Some(target);
    while let Some(c) = cur {
        if let Ok(e) = dom.element(c) {
            // Interactive controls (text inputs, textarea, select) and editing hosts are not
            // dragged by an author `draggable=true` (nor by an ancestor's), so dragging from
            // their border or body interacts with or selects inside the control instead (WPT
            // html/editing/dnd/interactiveelements/*). A `draggable` descendant strictly inside
            // an editing host is found before reaching the host and still drags normally.
            if (e.is_html() && matches!(&*e.name.local, "select" | "textarea"))
                || is_text_control(dom, c)
                || crate::editing::editing_host(dom, c) == Some(c)
            {
                return None;
            }
            let draggable = e.attr("draggable");
            if draggable.is_some_and(|d| d.eq_ignore_ascii_case("true")) {
                return Some(c);
            }
            let auto = !draggable.is_some_and(|d| d.eq_ignore_ascii_case("false"));
            if auto && e.is_html() && *e.local_name() == *"img" && dom.natural_size(c).is_some() {
                return Some(c);
            }
            if auto && e.is_html() && *e.local_name() == *"a" && e.attr("href").is_some() {
                return Some(c);
            }
        }
        cur = dom.parent(c).ok().flatten();
    }
    None
}

/// Image drag data, as Chrome fills it before dragstart: the URL is the
/// enclosing link's when the image is inside one, else the image's.
fn image_items(page: &PageDom, img: NodeId) -> Vec<DragItem> {
    let dom = page.dom.borrow();
    let Ok(e) = dom.element(img) else { return Vec::new() };
    if !(e.is_html() && *e.local_name() == *"img") {
        return Vec::new();
    }
    let Some(src) = e.attr("src") else { return Vec::new() };
    let mut url = crate::html::resolve_url(&dom, img, src);
    let mut cur = dom.parent(img).ok().flatten();
    while let Some(c) = cur {
        if let Ok(a) = dom.element(c) {
            if a.is_html() && *a.local_name() == *"a" {
                if let Some(href) = a.attr("href") {
                    url = crate::html::resolve_url(&dom, c, href);
                    break;
                }
            }
        }
        cur = dom.parent(c).ok().flatten();
    }
    let html = dom.outer_html(img).unwrap_or_default();
    vec![
        DragItem { mime_type: "text/uri-list".into(), data: url.clone(), title: None, base_url: None },
        DragItem { mime_type: "text/html".into(), data: html, title: None, base_url: Some(url) },
    ]
}

fn mask_of(effect_allowed: &str) -> i64 {
    match effect_allowed {
        "none" => 0,
        "copy" => OP_COPY,
        "link" => OP_LINK,
        "move" => OP_MOVE,
        "copyLink" => OP_COPY | OP_LINK,
        "copyMove" => OP_COPY | OP_MOVE,
        "linkMove" => OP_LINK | OP_MOVE,
        _ => -1,
    }
}

fn allowed_ops(mask: i64) -> i64 {
    if mask < 0 {
        OP_ALL
    } else {
        mask & OP_ALL
    }
}

fn effect_allowed_of(mask: i64) -> &'static str {
    match allowed_ops(mask) {
        0 => "none",
        OP_COPY => "copy",
        OP_LINK => "link",
        OP_MOVE => "move",
        3 => "copyLink",
        17 => "copyMove",
        18 => "linkMove",
        _ => "all",
    }
}

/// The `effectAllowed` a drag target's DataTransfer reports. In a drag the engine drives (no
/// client between the source and the target) the `drop` event's store keeps "uninitialized"
/// while the in-page source never assigned a valid effectAllowed (measured in Chrome: its
/// dragenter and dragover still read "all"; the mask round trip alone cannot tell that from
/// "all"); in one a client dispatches (`Input.dispatchDragEvent`) the target's allowed
/// operations are the mask the client sent, -1 being "all".
fn target_effect_allowed(source: &Option<(NodeId, Rc<NativeTransfer>)>, data: &DragData, drop: bool) -> String {
    let mask = data.drag_operations_mask;
    match source {
        Some((_, transfer)) if drop && data.from_source && mask < 0 && transfer.effect_allowed() == "uninitialized" => {
            "uninitialized".to_string()
        }
        _ => effect_allowed_of(mask).to_string(),
    }
}

/// Chrome's default operation for what the source allows: copy, then move,
/// then link; None when it allows nothing.
fn default_operation(mask: i64) -> Option<&'static str> {
    let ops = allowed_ops(mask);
    [("copy", OP_COPY), ("move", OP_MOVE), ("link", OP_LINK)]
        .into_iter()
        .find(|(_, bit)| ops & bit != 0)
        .map(|(n, _)| n)
}

/// The operation a target accepting the drag gets. A listener that assigned
/// dropEffect gets that operation when the source allows it; an assigned
/// "none" means no operation (no drop event, dragend reports "none"). A
/// listener that only canceled the event leaves dropEffect unset (it still
/// reads "none", as in Chrome) and gets Chrome's default.
fn accepted_operation(transfer: &NativeTransfer, mask: i64) -> Option<&'static str> {
    if !transfer.drop_effect_assigned() {
        return default_operation(mask);
    }
    let ops = allowed_ops(mask);
    let drop_effect = transfer.drop_effect();
    let named = [("copy", OP_COPY), ("link", OP_LINK), ("move", OP_MOVE)];
    named.iter().find(|(name, _)| *name == drop_effect).and_then(|&(name, bit)| (ops & bit != 0).then_some(name))
}

fn drag_event(
    page: &Rc<PageDom>,
    ty: &str,
    m: &MouseInput,
    cancelable: bool,
    transfer: &NativeTransfer,
    related: Option<NodeId>,
) -> EventData {
    let ev = mouse_event(page, EventInterface::DragEvent, ty, m, cancelable);
    {
        let mut f = ev.fields.borrow_mut();
        f.data_transfer = Some(transfer.reference.clone());
        f.related_target = related.and_then(|r| key_of(page, r));
    }
    ev
}

/// Fires `ty` on `target` with `transfer` in `mode`, disabling the store
/// afterwards. Returns false if the event was canceled. `related` is the event's
/// `relatedTarget` (HTML: the previous drag target for `dragenter`, the new one for `dragleave`).
#[allow(clippy::too_many_arguments)]
fn fire_drag(
    page: &Rc<PageDom>,
    target: NodeId,
    ty: &str,
    m: &MouseInput,
    cancelable: bool,
    transfer: &NativeTransfer,
    mode: Mode,
    related: Option<NodeId>,
) -> bool {
    let Some(key) = key_of(page, target) else { return true };
    transfer.set_mode(mode);
    let not_canceled = fire(page, key, &drag_event(page, ty, m, cancelable, transfer, related));
    transfer.set_mode(Mode::Disabled);
    not_canceled
}

/// Link drag data, as Chrome fills it before dragstart.
fn link_items(page: &PageDom, link: NodeId) -> Vec<DragItem> {
    let dom = page.dom.borrow();
    let Ok(e) = dom.element(link) else { return Vec::new() };
    if !(e.is_html() && *e.local_name() == *"a") {
        return Vec::new();
    }
    let Some(href) = e.attr("href") else { return Vec::new() };
    let url = crate::html::resolve_url(&dom, link, href);
    let title = dom.inner_text(page.layout().style(), link).unwrap_or_default();
    let html = dom.outer_html(link).unwrap_or_default();
    vec![
        DragItem { mime_type: "text/uri-list".into(), data: url.clone(), title: Some(title), base_url: None },
        DragItem { mime_type: "text/plain".into(), data: url.clone(), title: None, base_url: None },
        DragItem { mime_type: "text/html".into(), data: html, title: None, base_url: Some(url) },
    ]
}

fn start_drag(page: &Rc<PageDom>, pointer_target: NodeId, m: &MouseInput) -> Option<DragData> {
    if m.buttons & 1 == 0 || page.drag.borrow().is_some() {
        return None;
    }
    let (source, x0, y0) = page.drag_candidate.get()?;
    if (m.x - x0).abs() < DRAG_THRESHOLD && (m.y - y0).abs() < DRAG_THRESHOLD {
        return None;
    }
    page.drag_candidate.set(None);
    if !page.dom.borrow().is_connected(source).unwrap_or(false) {
        return None;
    }
    let mut defaults = link_items(page, source);
    if defaults.is_empty() {
        defaults = image_items(page, source);
    }
    if defaults.is_empty() {
        // The selected text of a text control, or of the document, under the press.
        let text = control_selected_text(&page.dom.borrow(), source).or_else(|| doc_selection_drag(page, source, x0, y0));
        if let Some(text) = text {
            defaults = vec![DragItem { mime_type: "text/plain".into(), data: text, title: None, base_url: None }];
        }
    }
    let strings: Vec<_> = defaults.iter().map(|i| (i.mime_type.clone(), i.data.clone())).collect();
    let transfer = Rc::new(NativeTransfer::new(page, &strings, "uninitialized", Mode::ReadWrite)?);
    let doc = page.document();
    if !fire_drag(page, source, "dragstart", m, true, &transfer, Mode::ReadWrite, None)
        || page.is_disposed()
        || page.document() != doc
    {
        return None;
    }
    // The pointer stream ends: pointercancel, lostpointercapture (if captured), and no click on release.
    if let Some(key) = key_of(page, pointer_target) {
        let released = MouseInput { buttons: 0, ..m.clone() };
        fire(page, key, &mouse_event(page, EventInterface::PointerEvent, "pointercancel", &released, false));
        let mut cap = page.mouse_capture.get();
        cap.pending = None;
        if let Some(cur) = cap.current.take() {
            page.mouse_capture.set(cap);
            if !page.is_disposed() {
                let connected = {
                    let dom = page.dom.borrow();
                    dom.is_connected(cur).unwrap_or(false) && dom.node_document(cur).ok() == Some(page.document())
                };
                let at = if connected { cur } else { page.document() };
                if let Some(k) = key_of(page, at) {
                    fire(page, k, &mouse_event(page, EventInterface::PointerEvent, "lostpointercapture", &released, false));
                }
            }
        } else {
            page.mouse_capture.set(cap);
        }
        // Pointer Events "suppressing a pointer event stream": the cancel is followed by
        // `pointerout` and `pointerleave` (relatedTarget null) as for any pointer that ceases to
        // exist over its target, `pointerleave` along the target's whole ancestor chain.
        if !page.is_disposed() {
            if !crate::target::unheard(page, "pointerout") {
                fire(page, key, &mouse_event(page, EventInterface::PointerEvent, "pointerout", &released, true));
            }
            if !crate::target::unheard(page, "pointerleave") {
                let chain = hover_chain(page, pointer_target);
                for n in chain {
                    if !page.dom.borrow().is_connected(n).unwrap_or(false) {
                        continue;
                    }
                    if let Some(k) = key_of(page, n) {
                        fire(page, k, &mouse_event(page, EventInterface::PointerEvent, "pointerleave", &released, false));
                    }
                }
            }
        }
    }
    page.clear_press_targets();
    let items = transfer
        .drag_strings()
        .into_iter()
        .map(|(mime_type, data)| {
            // Prefilled link entries keep Chrome's title/baseURL metadata.
            let default = defaults.iter().find(|d| d.mime_type == mime_type && d.data == data);
            DragItem {
                title: default.and_then(|d| d.title.clone()),
                base_url: default.and_then(|d| d.base_url.clone()),
                mime_type,
                data,
            }
        })
        .collect();
    let data = DragData { items, drag_operations_mask: mask_of(&transfer.effect_allowed()), from_source: true };
    *page.drag.borrow_mut() =
        Some(DragSession { source: Some((source, transfer)), target: None, only_dragover: false, operation: None });
    Some(data)
}

/// Target-side entries in Chrome's order: text, URL and HTML first, then
/// other formats as given.
fn target_strings(data: &DragData) -> Vec<(String, String)> {
    let rank = |t: &str| match t {
        "text/plain" => 0,
        "text/uri-list" => 1,
        "text/html" => 2,
        _ => 3,
    };
    let mut items: Vec<_> = data.items.iter().map(|i| (i.mime_type.to_ascii_lowercase(), i.data.clone())).collect();
    items.sort_by_key(|(t, _)| rank(t));
    items
}

fn fire_source_drag(page: &Rc<PageDom>, source: &Option<(NodeId, Rc<NativeTransfer>)>, m: &MouseInput) {
    if let Some((node, transfer)) = source {
        fire_drag(page, *node, "drag", m, true, transfer, Mode::Protected, None);
    }
}

/// Blink UpdateDragAndDrop: drag on the source, then dragenter on a new
/// target and dragleave on the old one, or dragover on the same target.
fn update_drag(
    page: &Rc<PageDom>,
    m: &MouseInput,
    data: &DragData,
    files: &[crate::file::FileEntry],
) -> Result<(), String> {
    let target = pointer_target(page, m.x, m.y, true);
    let (source, current, mut only_dragover) = {
        let drag = page.drag.borrow();
        let s = drag.as_ref().ok_or("no drag in progress")?;
        (s.source.clone(), s.target, s.only_dragover)
    };
    let transfer = NativeTransfer::with_files(
        page,
        &target_strings(data),
        files,
        &target_effect_allowed(&source, data, false),
        Mode::Protected,
    )
    .ok_or("no script context for the drag")?;
    // Chrome's engine-driven drag starts dragenter and dragover with the default operation the
    // source allows as their dropEffect (copy for "all"), where a client-dispatched one reads "none".
    if data.from_source {
        if let Some(op) = default_operation(data.drag_operations_mask) {
            transfer.set_drop_effect(op);
        }
    }
    let mut accepted = false;
    if target != current {
        if let Some(t) = target {
            fire_source_drag(page, &source, m);
            accepted = !fire_drag(page, t, "dragenter", m, true, &transfer, Mode::Protected, current);
        }
        if let Some(c) = current {
            transfer.set_drop_effect("none");
            fire_drag(page, c, "dragleave", m, false, &transfer, Mode::Protected, target);
        }
        if target.is_some() {
            only_dragover = true;
        }
    } else if let Some(t) = target {
        if !only_dragover {
            fire_source_drag(page, &source, m);
        }
        accepted = !fire_drag(page, t, "dragover", m, true, &transfer, Mode::Protected, None);
        only_dragover = false;
    }
    let operation =
        if accepted { accepted_operation(&transfer, data.drag_operations_mask) } else { None };
    if let Some(s) = page.drag.borrow_mut().as_mut() {
        s.target = target;
        s.only_dragover = only_dragover;
        s.operation = operation;
    }
    Ok(())
}

fn end_drag(page: &Rc<PageDom>, source: &Option<(NodeId, Rc<NativeTransfer>)>, m: &MouseInput, effect: &str) {
    if let Some((node, transfer)) = source {
        transfer.set_drop_effect(effect);
        let released = MouseInput { buttons: 0, ..m.clone() };
        fire_drag(page, *node, "dragend", &released, false, transfer, Mode::Protected, None);
    }
}

/// CDP `Input.dispatchDragEvent` for the page's drag session. dragEnter and
/// dragOver update the drop target; drop fires `drop` when the target
/// accepted the drag (else drag/dragleave), then `dragend` on the source;
/// dragCancel fires only `dragend`. A dragEnter without a session starts a
/// drag entering from outside the page.
pub fn dispatch_drag(
    page: &Rc<PageDom>,
    kind: DragKind,
    x: f64,
    y: f64,
    data: &DragData,
    modifiers: Modifiers,
) -> Result<(), String> {
    dispatch_drag_files(page, kind, x, y, data, &[], modifiers)
}

pub fn dispatch_drag_files(
    page: &Rc<PageDom>,
    kind: DragKind,
    x: f64,
    y: f64,
    data: &DragData,
    files: &[crate::file::FileEntry],
    modifiers: Modifiers,
) -> Result<(), String> {
    drag_step(page, kind, x, y, data, files, modifiers).map(|_| ())
}

/// [`dispatch_drag_files`], reporting the operation a `Drop` carried out (`None` for any other
/// kind, and for a drop nobody accepted).
fn drag_step(
    page: &Rc<PageDom>,
    kind: DragKind,
    x: f64,
    y: f64,
    data: &DragData,
    files: &[crate::file::FileEntry],
    modifiers: Modifiers,
) -> Result<Option<&'static str>, String> {
    // (The drag the engine drives is a held left button: Chrome's drag events carry it until the
    // `dragend`, which `end_drag` sends without.)
    let m = MouseInput { x, y, modifiers, buttons: u16::from(data.from_source), ..MouseInput::default() };
    if page.drag.borrow().is_none() {
        match kind {
            DragKind::Cancel => return Ok(None),
            DragKind::Drop => return Err("no drag in progress".into()),
            DragKind::Enter | DragKind::Over => {}
        }
        *page.drag.borrow_mut() =
            Some(DragSession { source: None, target: None, only_dragover: false, operation: None });
    }
    match kind {
        DragKind::Enter | DragKind::Over => {
            update_drag(page, &m, data, files)?;
            // The drag the engine drives follows a dragenter with the target's first dragover at
            // once (Chrome's DragController does, in the same update; a client sends its own).
            if data.from_source && page.drag.borrow().as_ref().is_some_and(|s| s.only_dragover) {
                update_drag(page, &m, data, files)?;
            }
            Ok(None)
        }
        DragKind::Drop => {
            if page.drag.borrow().as_ref().is_some_and(|s| s.only_dragover) {
                update_drag(page, &m, data, files)?;
            }
            let Some(session) = page.drag.borrow_mut().take() else { return Ok(None) };
            let mut dropped = None;
            match (session.operation, session.target) {
                (Some(operation), Some(target)) => {
                    let transfer = NativeTransfer::with_files(
                        page,
                        &target_strings(data),
                        files,
                        &target_effect_allowed(&session.source, data, true),
                        Mode::ReadOnly,
                    )
                    .ok_or("no script context for the drag")?;
                    transfer.set_drop_effect(operation);
                    fire_drag(page, target, "drop", &m, true, &transfer, Mode::ReadOnly, None);
                    end_drag(page, &session.source, &m, operation);
                    dropped = Some(operation);
                }
                (_, target) => {
                    fire_source_drag(page, &session.source, &m);
                    if let Some(t) = target {
                        if let Some(transfer) = NativeTransfer::with_files(
                            page,
                            &target_strings(data),
                            files,
                            &target_effect_allowed(&session.source, data, false),
                            Mode::Protected,
                        ) {
                            fire_drag(page, t, "dragleave", &m, false, &transfer, Mode::Protected, None);
                        }
                    }
                    end_drag(page, &session.source, &m, "none");
                }
            }
            Ok(dropped)
        }
        DragKind::Cancel => {
            if let Some(session) = page.drag.borrow_mut().take() {
                end_drag(page, &session.source, &m, "none");
            }
            Ok(None)
        }
    }
}

/// The drag in `page` leaves its current drop target: `dragleave` there, and the next update
/// enters afresh. The session stays (a drag entering from another document has no source and is
/// dropped by [`dispatch_drag_leave`]).
fn leave_drag_target(page: &Rc<PageDom>, data: &DragData, m: &MouseInput) {
    let (source, target) = match page.drag.borrow().as_ref() {
        Some(s) => (s.source.clone(), s.target),
        None => return,
    };
    let Some(target) = target else { return };
    if let Some(transfer) = NativeTransfer::with_files(
        page,
        &target_strings(data),
        &[],
        &target_effect_allowed(&source, data, false),
        Mode::Protected,
    ) {
        transfer.set_drop_effect("none");
        fire_drag(page, target, "dragleave", m, false, &transfer, Mode::Protected, None);
    }
    if let Some(s) = page.drag.borrow_mut().as_mut() {
        s.target = None;
        s.only_dragover = false;
        s.operation = None;
    }
}

/// An engine-driven drag whose pointer went on to another document (another frame of the page):
/// `page` is told it left, as Chrome's per-frame drag controllers are (`dragleave` at its drop
/// target). A document the drag only entered from elsewhere has nothing more to keep.
pub fn dispatch_drag_leave(page: &Rc<PageDom>, x: f64, y: f64, data: &DragData, modifiers: Modifiers) {
    let m = MouseInput { x, y, modifiers, buttons: u16::from(data.from_source), ..MouseInput::default() };
    leave_drag_target(page, data, &m);
    if page.drag.borrow().as_ref().is_some_and(|s| s.source.is_none()) {
        *page.drag.borrow_mut() = None;
    }
}

/// An engine-driven drag started in `source` whose pointer is over `over`, another document of the
/// same page (a frame, or the page around one), at (`x`, `y`) in `over`'s viewport. Chrome runs one
/// drag for the whole tab: `over` gets the drag as one entering from outside (a fresh DataTransfer
/// from the drag's data), and `source` still gets its `dragend` with the operation `over` carried out.
pub fn dispatch_drag_across(
    source: &Rc<PageDom>,
    over: &Rc<PageDom>,
    kind: DragKind,
    x: f64,
    y: f64,
    data: &DragData,
    modifiers: Modifiers,
) -> Result<(), String> {
    // The same drag, as seen by a document it is not from: held button, the source's allowed operations.
    let entering = DragData { from_source: true, ..data.clone() };
    let m = MouseInput { x, y, modifiers, buttons: 1, ..MouseInput::default() };
    // (Its own drop target hears the pointer leave it, whichever of the two comes next.)
    leave_drag_target(source, data, &m);
    match kind {
        DragKind::Enter | DragKind::Over => {
            // The source still hears its `drag` while the pointer is elsewhere.
            let src = source.drag.borrow().as_ref().and_then(|s| s.source.clone());
            fire_source_drag(source, &src, &m);
            drag_step(over, kind, x, y, &entering, &[], modifiers).map(|_| ())
        }
        DragKind::Drop => {
            if over.drag.borrow().is_none() {
                drag_step(over, DragKind::Over, x, y, &entering, &[], modifiers)?;
            }
            let operation = drag_step(over, DragKind::Drop, x, y, &entering, &[], modifiers)?;
            let session = source.drag.borrow_mut().take();
            if let Some(session) = session {
                end_drag(source, &session.source, &m, operation.unwrap_or("none"));
            }
            Ok(())
        }
        DragKind::Cancel => {
            dispatch_drag_leave(over, x, y, data, modifiers);
            dispatch_drag(source, DragKind::Cancel, x, y, data, modifiers)
        }
    }
}

fn common_ancestor(dom: &Dom, a: NodeId, b: NodeId) -> Option<NodeId> {
    let mut cur = Some(a);
    while let Some(c) = cur {
        if dom.contains(c, b).unwrap_or(false) {
            return Some(c);
        }
        cur = dom.parent(c).ok().flatten();
    }
    None
}

/// HTML `accesskey` keyboard activation (`Ctrl+Alt+<key>` on macOS, `Shift+Alt+<key>` elsewhere).
fn accesskey_action(page: &Rc<PageDom>, doc: NodeId, k: &KeyInput) -> bool {
    if !(k.modifiers.alt && (k.modifiers.ctrl || k.modifiers.shift) && !k.modifiers.meta) {
        return false;
    }
    let mut chars = k.key.chars();
    let (Some(ch), None) = (chars.next(), chars.next()) else {
        return false;
    };
    let found = {
        let dom = page.dom.borrow();
        let Ok(nodes) = dom.shadow_including_nodes(doc) else { return false };
        nodes.into_iter().find(|&id| {
            let Ok(Some(ak)) = dom.get_attribute(id, "accesskey") else { return false };
            if dom.is_disabled(id).unwrap_or(false) {
                return false;
            }
            ak.split_ascii_whitespace().any(|tok| {
                let mut tc = tok.chars();
                match (tc.next(), tc.next()) {
                    (Some(c), None) => c == ch || (c.is_ascii() && ch.is_ascii() && c.eq_ignore_ascii_case(&ch)),
                    _ => false,
                }
            })
        })
    };
    let Some(el) = found else { return false };
    page.pointer_modality.set(false);
    focus_element(page, el);
    let ev = EventCore::trusted(page, EventInterface::PointerEvent, "click", true, true);
    {
        let mut f = ev.fields.borrow_mut();
        f.pointer_id = -1;
        f.pointer_type = String::new();
    }
    ev.state.borrow_mut().composed = true;
    if dispatch_with_activation(page, el, &ev) {
        let option_select = {
            let dom = page.dom.borrow();
            (local(&dom, el).as_deref() == Some("option"))
                .then(|| dom.option_nearest_select(el).ok().flatten())
                .flatten()
                .filter(|&s| !dom.is_disabled(el).unwrap_or(true) && !dom.is_disabled(s).unwrap_or(true))
        };
        if let Some(select) = option_select {
            let (multiple, was_selected) = {
                let dom = page.dom.borrow();
                (
                    dom.has_attribute(select, "multiple").unwrap_or(false),
                    dom.option_selected(el).unwrap_or(false),
                )
            };
            let next = if multiple { !was_selected } else { true };
            let _ = page.dom.borrow_mut().set_option_selected(el, next);
            if next != was_selected {
                fire_control_change(page, select);
            }
        }
    }
    true
}

#[derive(Clone, Default)]
pub(crate) struct MultiFieldState {
    focused_field: usize,
    fields: [Option<String>; 6],
}

fn multifield_kind(dom: &Dom, el: NodeId) -> Option<InputType> {
    if local(dom, el).as_deref() != Some("input") {
        return None;
    }
    match dom.input_type(el).ok()? {
        t @ (InputType::Date | InputType::Time | InputType::DateTimeLocal) => Some(t),
        _ => None,
    }
}

fn is_multifield_input(dom: &Dom, el: NodeId) -> bool {
    multifield_kind(dom, el).is_some()
}

fn multifield_count(kind: InputType) -> usize {
    match kind {
        InputType::Date | InputType::Time => 3,
        InputType::DateTimeLocal => 6,
        _ => 0,
    }
}

fn multifield_parse_value(kind: InputType, val: &str) -> [Option<String>; 6] {
    let mut f: [Option<String>; 6] = Default::default();
    let parse_date = |s: &str, f: &mut [Option<String>; 6]| {
        let mut parts = s.split('-');
        if let (Some(y), Some(m), Some(d)) = (parts.next(), parts.next(), parts.next()) {
            f[0] = Some(m.to_owned());
            f[1] = Some(d.to_owned());
            f[2] = Some(y.to_owned());
        }
    };
    let parse_time = |s: &str, f: &mut [Option<String>; 6], base: usize| {
        let mut parts = s.split(':');
        if let (Some(hh), Some(mm)) = (parts.next(), parts.next()) {
            if let Ok(h24) = hh.parse::<u32>() {
                let (h12, ampm) = match h24 {
                    0 => (12, "AM"),
                    1..=11 => (h24, "AM"),
                    12 => (12, "PM"),
                    _ => (h24 - 12, "PM"),
                };
                f[base] = Some(format!("{h12:02}"));
                f[base + 1] = Some(mm.to_owned());
                f[base + 2] = Some(ampm.to_owned());
            }
        }
    };
    match kind {
        InputType::Date => parse_date(val, &mut f),
        InputType::Time => parse_time(val, &mut f, 0),
        InputType::DateTimeLocal => {
            if let Some((d, t)) = val.split_once('T') {
                parse_date(d, &mut f);
                parse_time(t, &mut f, 3);
            }
        }
        _ => {}
    }
    f
}

fn multifield_format(kind: InputType, f: &[Option<String>; 6]) -> Option<String> {
    let fmt_date = || -> Option<String> {
        let m: u32 = f[0].as_deref()?.parse().ok()?;
        let d: u32 = f[1].as_deref()?.parse().ok()?;
        let y: u32 = f[2].as_deref()?.parse().ok()?;
        if !(1..=12).contains(&m) || !(1..=31).contains(&d) || y == 0 {
            return None;
        }
        Some(format!("{y:04}-{m:02}-{d:02}"))
    };
    let fmt_time = |base: usize| -> Option<String> {
        let h: u32 = f[base].as_deref()?.parse().ok()?;
        let m: u32 = f[base + 1].as_deref()?.parse().ok()?;
        let ampm = f[base + 2].as_deref()?;
        if !(1..=12).contains(&h) || m > 59 {
            return None;
        }
        let h24 = match (h, ampm) {
            (12, "AM") => 0,
            (1..=11, "AM") => h,
            (12, "PM") => 12,
            (1..=11, "PM") => h + 12,
            _ => return None,
        };
        Some(format!("{h24:02}:{m:02}"))
    };
    match kind {
        InputType::Date => fmt_date(),
        InputType::Time => fmt_time(0),
        InputType::DateTimeLocal => Some(format!("{}T{}", fmt_date()?, fmt_time(3)?)),
        _ => None,
    }
}

fn multifield_on_focus(page: &PageDom, el: NodeId) {
    let info = {
        let dom = page.dom.borrow();
        multifield_kind(&dom, el).map(|k| (k, dom.value(el).unwrap_or_default()))
    };
    if let Some((kind, val)) = info {
        let fields = if val.is_empty() { Default::default() } else { multifield_parse_value(kind, &val) };
        page.multifield_inputs.borrow_mut().insert(el, MultiFieldState { focused_field: 0, fields });
    }
}

fn multifield_key_action(page: &Rc<PageDom>, el: NodeId, k: &KeyInput) -> bool {
    let kind = {
        let dom = page.dom.borrow();
        let Some(kind) = multifield_kind(&dom, el) else { return false };
        if dom.is_disabled(el).unwrap_or(false) || dom.has_attribute(el, "readonly").unwrap_or(false) {
            return false;
        }
        kind
    };
    let count = multifield_count(kind);
    let mut map = page.multifield_inputs.borrow_mut();
    let st = map.entry(el).or_default();
    if k.key == "Tab" {
        if k.modifiers.shift {
            if st.focused_field > 0 {
                st.focused_field -= 1;
                return true;
            }
            return false;
        }
        if st.focused_field + 1 < count {
            st.focused_field += 1;
            return true;
        }
        return false;
    }
    if k.key == "Backspace" || k.key == "Delete" {
        st.fields[st.focused_field] = None;
        drop(map);
        let had_value = page.dom.borrow().value(el).is_ok_and(|v| !v.is_empty());
        if had_value {
            let mut dom = page.dom.borrow_mut();
            let _ = dom.set_value(el, "");
            let _ = dom.set_user_validity(el, true);
        }
        return true;
    }
    let idx = st.focused_field;
    let is_ampm = (kind == InputType::Time && idx == 2) || (kind == InputType::DateTimeLocal && idx == 5);
    let mut chs = k.key.chars();
    let (Some(ch), None) = (chs.next(), chs.next()) else {
        return false;
    };
    if is_ampm {
        match ch.to_ascii_lowercase() {
            'a' => st.fields[idx] = Some("AM".into()),
            'p' => st.fields[idx] = Some("PM".into()),
            _ => return true,
        }
    } else if ch.is_ascii_digit() {
        let max_len = if (kind == InputType::Date || kind == InputType::DateTimeLocal) && idx == 2 { 4 } else { 2 };
        let entry = st.fields[idx].get_or_insert_with(String::new);
        if entry.len() >= max_len {
            entry.clear();
        }
        entry.push(ch);
    } else {
        return false;
    }
    let formatted = multifield_format(kind, &st.fields);
    drop(map);
    if let Some(val) = formatted {
        let mut dom = page.dom.borrow_mut();
        let _ = dom.set_value(el, &val);
        let _ = dom.set_user_validity(el, true);
    }
    true
}

/// [`crate::thread_state::reset_thread`]'s part: [`focus_element_from_script`] restores the
/// option when it returns, so outside of a call it is unset.
pub(crate) fn thread_leftover() -> Option<&'static str> {
    // The last press is keyed by a page's address, which a later page may reuse: forgotten.
    LAST_PRESS.with(|c| c.borrow_mut().take());
    if TRUSTED_ACTIVATION.with(std::cell::Cell::get) {
        return Some("input::TRUSTED_ACTIVATION");
    }
    FOCUS_VISIBLE_OPTION.with(|f| f.get().is_some()).then_some("input::FOCUS_VISIBLE_OPTION")
}
