//! `HTMLInputElement.showPicker()` and `HTMLSelectElement.showPicker()` (HTML § 4.10.5.1.x,
//! § 4.10.7): the checks and the user-activation consumption of a same-origin call.
//!
//! The steps run in the spec's order: the mutability check (`InvalidStateError`, without
//! consuming activation), the cross-origin check (`SecurityError` in a document whose origin is not
//! its top-level origin, except for file and color inputs), the transient-activation check
//! (`NotAllowedError`), for a select the being-rendered check (`NotSupportedError`), and then the
//! activation is consumed.
//!
//! Not done here:
//! - "Show the picker, if applicable": this headless browser has no picker UI, so nothing is
//!   shown and no event, focus or value change follows. A successful call only consumes the
//!   activation.

use std::rc::Rc;

use pyro_dom::forms::InputType;
use pyro_dom::{Dom, NodeId};
use pyro_js::{JsError, JsResult, Scope, Value};

use crate::node::NodeData;
use crate::page::PageDom;
use crate::util::*;

/// `input.showPicker()`.
pub(crate) fn input<'s>(s: &Scope<'s>, n: &NodeData) -> JsResult<Value<'s>> {
    let page = n.page();
    let mutable = {
        let dom = page.dom.borrow();
        let ty = dom.input_type(n.id).js()?;
        let readonly = readonly_applies(ty) && dom.has_attribute(n.id, "readonly").unwrap_or(false);
        !dom.is_disabled(n.id).unwrap_or(false) && !readonly
    };
    if !mutable {
        return Err(JsError::dom(
            "InvalidStateError",
            "Failed to execute 'showPicker' on 'HTMLInputElement': HTMLInputElement::showPicker() cannot be used on immutable controls.",
        ));
    }
    if !matches!(page.dom.borrow().input_type(n.id).js()?, InputType::File | InputType::Color) {
        require_top_level_origin(page, "HTMLInputElement")?;
    }
    require_activation(page, "HTMLInputElement")?;
    page.consume_transient_activation();
    if input_has_picker(&page.dom.borrow(), n.id) {
        crate::popover::show_input_picker(page, n.id);
    }
    Ok(s.undefined())
}

/// Whether `el` is an `<input>` that has a picker (date/time/color or a `list` pointing to a
/// `<datalist>`).
pub(crate) fn input_has_picker(dom: &Dom, el: NodeId) -> bool {
    let Ok(ty) = dom.input_type(el) else {
        return false;
    };
    if matches!(
        ty,
        InputType::Color
            | InputType::Date
            | InputType::DateTimeLocal
            | InputType::Month
            | InputType::Time
            | InputType::Week
    ) {
        return true;
    }
    let list_applies = matches!(
        ty,
        InputType::Text
            | InputType::Search
            | InputType::Url
            | InputType::Tel
            | InputType::Email
            | InputType::Number
            | InputType::Range
    );
    if !list_applies {
        return false;
    }
    let Ok(root) = dom.root_node(el, false) else {
        return false;
    };
    dom.get_attribute(el, "list")
        .ok()
        .flatten()
        .and_then(|id| dom.get_element_by_id(root, id).ok().flatten())
        .and_then(|host| dom.resolve_reference_target(host).ok().flatten())
        .is_some_and(|target| dom.element(target).is_ok_and(|e| e.is_html() && &*e.name.local == "datalist"))
}

/// `select.showPicker()`.
pub(crate) fn select<'s>(s: &Scope<'s>, n: &NodeData) -> JsResult<Value<'s>> {
    let page = n.page();
    // `readonly` does not apply to a select: only a disabled one is immutable.
    if page.dom.borrow().is_disabled(n.id).unwrap_or(false) {
        return Err(JsError::dom(
            "InvalidStateError",
            "Failed to execute 'showPicker' on 'HTMLSelectElement': HTMLSelectElement::showPicker() cannot be used on immutable controls.",
        ));
    }
    require_top_level_origin(page, "HTMLSelectElement")?;
    require_activation(page, "HTMLSelectElement")?;
    if !being_rendered(page, n.id) {
        return Err(JsError::dom(
            "NotSupportedError",
            "Failed to execute 'showPicker' on 'HTMLSelectElement': HTMLSelectElement::showPicker() requires the select is rendered.",
        ));
    }
    page.consume_transient_activation();
    if crate::popover::is_dropdown_select(page, n.id) {
        crate::popover::show_select_picker(page, n.id);
    }
    Ok(s.undefined())
}

/// The `readonly` attribute applies to the text, search, URL, telephone, email, password,
/// date, month, week, time, local date and time, and number states.
fn readonly_applies(ty: InputType) -> bool {
    use InputType::*;
    matches!(ty, Text | Search | Url | Tel | Email | Password | Date | Month | Week | Time | DateTimeLocal | Number)
}

/// "If this's relevant settings object's origin is not same origin with its top-level origin, throw
/// a `SecurityError`": the picker of a frame of another origin than the top-level document's.
fn require_top_level_origin(page: &Rc<PageDom>, interface: &str) -> JsResult<()> {
    let mut top = page.clone();
    while let Some(crate::page::FrameContainer::Frame(parent, _)) = top.hooks().map(|h| h.container()) {
        top = parent;
    }
    if top.origin_key() == page.origin_key() {
        return Ok(());
    }
    Err(JsError::dom(
        "SecurityError",
        format!("Failed to execute 'showPicker' on '{interface}': {interface}::showPicker() called from cross-origin iframe."),
    ))
}

/// "If this's relevant global object does not have transient activation, throw a
/// `NotAllowedError`."
fn require_activation(page: &PageDom, interface: &str) -> JsResult<()> {
    if page.has_transient_activation() {
        return Ok(());
    }
    Err(JsError::dom(
        "NotAllowedError",
        format!("Failed to execute 'showPicker' on '{interface}': {interface}::showPicker() requires a user gesture."),
    ))
}

/// HTML "being rendered": the element has a box (not in a `display: none` subtree), and, as in
/// Chromium, no ancestor skips its contents with `content-visibility: hidden`.
pub(crate) fn being_rendered(page: &PageDom, el: NodeId) -> bool {
    let layout = page.layout();
    let dom = page.dom.borrow();
    if !dom.is_connected(el).unwrap_or(false) || !layout.is_visible(&dom, el) {
        return false;
    }
    let mut ancestor = dom.parent_element(el).ok().flatten();
    while let Some(a) = ancestor {
        if layout.computed_style_value(&dom, a, "content-visibility") == "hidden" {
            return false;
        }
        ancestor = dom.parent_element(a).ok().flatten();
    }
    true
}
