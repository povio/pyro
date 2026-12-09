//! Customizable combobox (`<input list=...>` with `appearance: base`) and
//! filterable `<select>` (`<input filter=...>` / `<select><input>`):
//! `beforefilter`, `:filtered`, `:active-option`, `<datalist>` popover triggering,
//! keyboard navigation and option activation.

use std::rc::Rc;

use pyro_dom::forms::InputType;
use pyro_dom::{Dom, NodeId};

use crate::event::{EventCore, EventInterface};
use crate::input::{fire_control_change, fire_simple, Modifiers};
use crate::page::PageDom;

#[derive(Copy, Clone)]
enum FilterTarget {
    Datalist(NodeId),
    Select { select: NodeId },
}

impl FilterTarget {
    fn owner(self) -> NodeId {
        match self {
            Self::Datalist(d) => d,
            Self::Select { select } => select,
        }
    }
}

fn is_html(dom: &Dom, el: NodeId, local: &str) -> bool {
    dom.element(el).is_ok_and(|e| e.is_html() && &*e.name.local == local)
}

fn resolve_id_target(dom: &Dom, scope_el: NodeId, attr: &str, expected_tag: &str) -> Option<NodeId> {
    let root = dom.root_node(scope_el, false).ok()?;
    let id = dom.get_attribute(scope_el, attr).ok().flatten()?;
    if id.is_empty() {
        return None;
    }
    let host = dom.get_element_by_id(root, id).ok().flatten()?;
    let target = dom.resolve_reference_target(host).ok().flatten()?;
    is_html(dom, target, expected_tag).then_some(target)
}

fn is_combobox_datalist(page: &PageDom, dom: &Dom, input: NodeId, datalist: NodeId) -> bool {
    let layout = page.layout();
    layout.computed_style_value(dom, input, "appearance") == "base"
        && layout.computed_style_value(dom, datalist, "appearance") == "base"
}

/// Resolves the `<datalist>` or `<select>` a connected, eligible `<input>` controls.
fn target_for_input(page: &PageDom, input: NodeId) -> Option<FilterTarget> {
    let dom = page.dom.borrow();
    if !is_html(&dom, input, "input") || !dom.is_connected(input).unwrap_or(false) || dom.is_disabled(input).unwrap_or(true) {
        return None;
    }
    let ty = dom.input_type(input).ok()?;
    if ty == InputType::Hidden {
        return None;
    }
    // 1. Sibling / IDREF `filter="..."` attribute (listbox `<select>` only).
    if let Some(select) = resolve_id_target(&dom, input, "filter", "select") {
        if !dom.is_select_dropdown_box(select) {
            return Some(FilterTarget::Select { select });
        }
        return None;
    }
    // 2. Nested `<input>` inside `<select>` (both listbox and dropdown).
    let mut cur = dom.parent(input).ok().flatten();
    while let Some(n) = cur {
        if is_html(&dom, n, "select") {
            return Some(FilterTarget::Select { select: n });
        }
        if is_html(&dom, n, "option") || is_html(&dom, n, "datalist") {
            break;
        }
        cur = dom.parent(n).ok().flatten();
    }
    // 3. Customizable combobox `<input list=...>` with `appearance: base`.
    let datalist = resolve_id_target(&dom, input, "list", "datalist")?;
    is_combobox_datalist(page, &dom, input, datalist).then_some(FilterTarget::Datalist(datalist))
}

/// Full Unicode case folding used for combobox / filterable-select substring matching.
fn fold_case(s: &str) -> String {
    s.chars().flat_map(char::to_lowercase).collect()
}

fn collect_datalist_options(dom: &Dom, datalist: NodeId) -> Vec<NodeId> {
    let mut out = Vec::new();
    let Ok(desc) = dom.descendants(datalist) else { return out };
    for n in desc.skip(1) {
        if is_html(dom, n, "option") {
            out.push(n);
        }
    }
    out
}

fn collect_options(dom: &Dom, target: FilterTarget) -> Vec<NodeId> {
    match target {
        FilterTarget::Datalist(dl) => collect_datalist_options(dom, dl),
        FilterTarget::Select { select } => dom.select_options(select).unwrap_or_default(),
    }
}

fn eligible_options(page: &PageDom, target: FilterTarget) -> Vec<NodeId> {
    let dom = page.dom.borrow();
    let layout = page.layout();
    collect_options(&dom, target)
        .into_iter()
        .filter(|&opt| {
            dom.is_connected(opt).unwrap_or(false)
                && !dom.is_disabled(opt).unwrap_or(true)
                && !dom.is_option_filtered(opt)
                && layout.computed_style_value(&dom, opt, "display") != "none"
        })
        .collect()
}

fn ensure_datalist_open(page: &Rc<PageDom>, input: NodeId, datalist: NodeId) {
    if !page.dom.borrow().is_popover_showing(datalist) {
        crate::popover::show_datalist_popover(page, datalist, input);
    }
}

fn scroll_option_into_view(page: &Rc<PageDom>, opt: NodeId) {
    let scrolled = page.layout.borrow_mut().reveal_for_focus(&page.dom.borrow(), opt);
    for target in scrolled {
        let node = match target {
            pyro_dom::layout::ScrollTarget::Viewport => None,
            pyro_dom::layout::ScrollTarget::Container(node) => Some(node),
        };
        crate::layout_api::fire_scroll(page, node);
    }
}

/// Returns whether `select` currently has an associated `<input>` filter control.
pub(crate) fn select_has_filter_input(dom: &Dom, select: NodeId) -> bool {
    if let Ok(desc) = dom.descendants(select) {
        for n in desc.skip(1) {
            if is_html(dom, n, "input") {
                return true;
            }
        }
    }
    if let Some(id) = dom.get_attribute(select, "id").ok().flatten().filter(|s| !s.is_empty()) {
        if let Ok(root) = dom.root_node(select, false) {
            if let Ok(nodes) = dom.descendants(root) {
                for n in nodes {
                    if is_html(dom, n, "input")
                        && dom.get_attribute(n, "filter").ok().flatten() == Some(id)
                    {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// Fires `beforefilter` and updates `:filtered` options for `input`.
fn apply_filter(page: &Rc<PageDom>, input: NodeId, clear_datalist_active: bool) {
    let Some(target) = target_for_input(page, input) else { return };
    if clear_datalist_active {
        if let FilterTarget::Datalist(dl) = target {
            let _ = page.dom.borrow_mut().set_active_option(dl, None);
        }
    }
    let key = {
        let dom = page.dom.borrow();
        dom.node_key(input)
    };
    let Some(key) = key else { return };
    let ev = EventCore::trusted(page, EventInterface::Event, "beforefilter", false, true);
    if !crate::target::fire(page, key, &ev) {
        return;
    }
    let Some(target) = target_for_input(page, input) else { return };
    let (needle_folded, options) = {
        let dom = page.dom.borrow();
        let val = dom.value(input).unwrap_or_default();
        (fold_case(&val), collect_options(&dom, target))
    };
    let mut dom = page.dom.borrow_mut();
    for opt in options {
        let filtered = if needle_folded.is_empty() {
            false
        } else {
            let text = dom.option_text(opt).unwrap_or_default();
            !fold_case(&text).contains(&needle_folded)
        };
        let _ = dom.set_option_filtered(opt, filtered);
    }
}

/// Runs when `el` finishes receiving focus (`focus_element_transition_inner`).
pub(crate) fn on_focus(page: &Rc<PageDom>, el: NodeId) {
    let Some(target) = target_for_input(page, el) else { return };
    match target {
        FilterTarget::Datalist(dl) => ensure_datalist_open(page, el, dl),
        FilterTarget::Select { select } => {
            let current = page.dom.borrow().active_option_for(select);
            if let Some(opt) = current {
                scroll_option_into_view(page, opt);
                return;
            }
            if let Some(first) = eligible_options(page, target).into_iter().next() {
                let _ = page.dom.borrow_mut().set_active_option(select, Some(first));
                scroll_option_into_view(page, first);
            }
        }
    }
}

/// Runs after script sets `input.value = ...`.
pub(crate) fn on_value_changed(page: &Rc<PageDom>, input: NodeId) {
    apply_filter(page, input, false);
}

/// Runs after user text input or deletion in `<input>`.
pub(crate) fn on_text_input(page: &Rc<PageDom>, input: NodeId) {
    if let Some(FilterTarget::Datalist(dl)) = target_for_input(page, input) {
        ensure_datalist_open(page, input, dl);
    }
    apply_filter(page, input, true);
}

fn option_chosen_value(dom: &Dom, opt: NodeId) -> String {
    if let Ok(Some(v)) = dom.get_attribute(opt, "value") {
        v.to_owned()
    } else {
        dom.option_text(opt).unwrap_or_default()
    }
}

fn activate_datalist_option(page: &Rc<PageDom>, input: NodeId, datalist: NodeId, option: NodeId) {
    if page.dom.borrow().is_disabled(option).unwrap_or(true) {
        return;
    }
    {
        let mut dom = page.dom.borrow_mut();
        let chosen = option_chosen_value(&dom, option);
        let len = pyro_dom::dom::utf16_len(&chosen);
        let _ = dom.set_value(input, &chosen);
        let _ = dom.set_selection_range(input, len, len);
        let _ = dom.set_active_option(datalist, None);
    }
    let _ = crate::popover::hide_popover(page, datalist, false, true, false, None);
    fire_simple(page, input, "input", true, false);
    fire_simple(page, input, "change", true, false);
}

/// Handles `mouseup` (or synthesized touch release) on a `<datalist>` `<option>`.
pub(crate) fn option_release(page: &Rc<PageDom>, target: NodeId) {
    let found = {
        let dom = page.dom.borrow();
        let mut cur = Some(target);
        let mut option = None;
        let mut datalist = None;
        while let Some(n) = cur {
            if option.is_none() && is_html(&dom, n, "option") {
                option = Some(n);
            } else if is_html(&dom, n, "datalist") {
                datalist = Some(n);
                break;
            }
            cur = dom.parent(n).ok().flatten();
        }
        match (option, datalist) {
            (Some(opt), Some(dl)) if dom.is_popover_showing(dl) => {
                dom.popover_invoker(dl).filter(|&inv| is_html(&dom, inv, "input")).map(|inv| (inv, dl, opt))
            }
            _ => None,
        }
    };
    if let Some((input, datalist, option)) = found {
        activate_datalist_option(page, input, datalist, option);
    }
}

/// Handles ArrowDown/ArrowUp/Backspace/Enter on a focused combobox or filterable-select `<input>`.
pub(crate) fn key_action(page: &Rc<PageDom>, target: NodeId, key: &str, modifiers: Modifiers) -> bool {
    if modifiers.ctrl || modifiers.meta || modifiers.alt {
        return false;
    }
    let Some(ft) = target_for_input(page, target) else { return false };
    match key {
        "ArrowDown" | "ArrowUp" => {
            let down = key == "ArrowDown";
            if let FilterTarget::Datalist(dl) = ft {
                ensure_datalist_open(page, target, dl);
            }
            let candidates = eligible_options(page, ft);
            if candidates.is_empty() {
                return true;
            }
            let owner = ft.owner();
            let current = page.dom.borrow().active_option_for(owner);
            let next = match (current.and_then(|c| candidates.iter().position(|&o| o == c)), ft, down) {
                (None, _, true) => candidates[0],
                (None, _, false) => candidates[candidates.len() - 1],
                (Some(i), FilterTarget::Datalist(_), true) => candidates[(i + 1) % candidates.len()],
                (Some(i), FilterTarget::Datalist(_), false) => candidates[(i + candidates.len() - 1) % candidates.len()],
                (Some(i), FilterTarget::Select { .. }, true) => candidates[(i + 1).min(candidates.len() - 1)],
                (Some(i), FilterTarget::Select { .. }, false) => candidates[i.saturating_sub(1)],
            };
            let _ = page.dom.borrow_mut().set_active_option(owner, Some(next));
            scroll_option_into_view(page, next);
            true
        }
        "Enter" => match ft {
            FilterTarget::Datalist(dl) => {
                let active = {
                    let dom = page.dom.borrow();
                    dom.is_popover_showing(dl).then(|| dom.active_option_for(dl)).flatten()
                };
                if let Some(opt) = active {
                    activate_datalist_option(page, target, dl, opt);
                    true
                } else {
                    false
                }
            }
            FilterTarget::Select { select } => {
                let active = page.dom.borrow().active_option_for(select);
                let Some(opt) = active else { return true };
                let (open, changed) = {
                    let mut dom = page.dom.borrow_mut();
                    let open = dom.is_select_picker_open(select);
                    let multiple = dom.has_attribute(select, "multiple").unwrap_or(false);
                    let changed = if multiple {
                        let selected = dom.option_selected(opt).unwrap_or(false);
                        let _ = dom.set_option_selected(opt, !selected);
                        true
                    } else {
                        let before = dom.selected_index(select).ok();
                        let index = dom.select_options(select).ok().and_then(|o| o.iter().position(|&x| x == opt));
                        if let Some(index) = index {
                            let _ = dom.set_selected_index(select, index as i32);
                        }
                        dom.selected_index(select).ok() != before
                    };
                    (open, changed)
                };
                if open {
                    crate::popover::hide_select_picker(page, select, true);
                }
                if changed {
                    fire_control_change(page, select);
                }
                true
            }
        },
        _ => false,
    }
}
