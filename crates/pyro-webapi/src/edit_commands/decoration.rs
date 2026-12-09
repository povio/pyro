//! The text-decoration lines requested for the next insertion at a rich caret.
use crate::{editing, page::PageDom};
use pyro_dom::{stylo::declarations::DeclarationBlock, Dom, NodeId};

#[derive(Clone, Copy, Default, PartialEq)]
pub(super) struct Lines {
    pub underline: bool,
    pub strike: bool,
    other: bool,
}

impl Lines {
    fn parse(value: &str) -> Self {
        let mut lines = Self::default();
        for token in value.split_ascii_whitespace() {
            match token {
                "underline" => lines.underline = true,
                "line-through" => lines.strike = true,
                "overline" | "blink" => lines.other = true,
                _ => {}
            }
        }
        lines
    }

    pub(super) fn at(page: &PageDom, dom: &Dom, node: NodeId) -> Self {
        let layout = page.layout();
        let mut el = if dom.element(node).is_ok() { Some(node) } else { dom.parent_element(node).ok().flatten() };
        let mut lines = Self::default();
        while let Some(n) = el {
            let own = Self::parse(&layout.computed_style_value(dom, n, "text-decoration-line"));
            lines.underline |= own.underline;
            lines.strike |= own.strike;
            lines.other |= own.other;
            el = dom.parent_element(n).ok().flatten();
        }
        lines
    }

    pub(super) fn reported(self, authored: Self) -> Self {
        if self == Self::default() {
            return self;
        }
        Self {
            underline: self.underline || authored.underline,
            strike: self.strike || authored.strike,
            other: self.other || authored.other,
        }
    }

    pub(super) fn has(self, tag: &str) -> bool {
        if tag == "u" {
            self.underline
        } else {
            self.strike
        }
    }

    pub(super) fn toggle(&mut self, tag: &str) {
        if tag == "u" {
            self.underline = !self.underline;
        } else {
            self.strike = !self.strike;
        }
    }
}

/// Only semantic formatting tags and explicit inline decorations can be
/// removed by an editing command. A link or a stylesheet rule stays in effect.
fn clear_carriers(dom: &mut Dom, host: NodeId, typed: NodeId, wanted: Lines) -> Option<()> {
    let mut element = dom.parent_element(typed).ok()?;
    while let Some(n) = element {
        if n == host {
            break;
        }
        let parent = dom.parent_element(n).ok()??;
        element = Some(parent);
        let tag = editing::local(dom, n);
        let remove_tag = match tag.as_str() {
            "u" => !wanted.underline,
            "s" | "strike" => !wanted.strike,
            _ => false,
        };
        let mut style = DeclarationBlock::parse(dom.get_attribute(n, "style").ok()?.unwrap_or(""));
        let value = style.value("text-decoration-line");
        let own = Lines::parse(&value);
        let inline = matches!(tag.as_str(), "span" | "u" | "s" | "strike") && (own.underline || own.strike);
        if !remove_tag && !inline {
            continue;
        }
        let mut edges = [(typed, 0), (typed, editing::len(dom, typed))];
        let middle = super::alignment::split_edge(dom, parent, typed, false, &mut edges)?;
        super::alignment::split_edge(dom, parent, typed, true, &mut edges)?;
        if inline {
            let remaining: Vec<_> =
                value.split_whitespace().filter(|line| !matches!(*line, "underline" | "line-through")).collect();
            if remaining.is_empty() {
                style.remove("text-decoration");
            } else {
                style.set("text-decoration-line", &remaining.join(" "), false)?;
            }
            if style.is_empty() {
                dom.remove_attribute(middle, "style").ok()?;
            } else {
                dom.set_attribute(middle, "style", &style.css_text()).ok()?;
            }
        }
        if tag == "span" || remove_tag {
            if dom.attributes(middle).ok()?.is_empty() {
                super::indentation::unwrap(dom, middle, &mut edges)?;
            } else if tag != "span" {
                super::indentation::rename(dom, middle, "span", &mut edges)?;
            }
        }
    }
    Some(())
}

pub(super) fn apply(page: &PageDom, dom: &mut Dom, host: NodeId, typed: NodeId, wanted: Lines) -> Option<()> {
    clear_carriers(dom, host, typed, wanted)?;
    let active = Lines::at(page, dom, typed);
    let add_underline = wanted.underline && !active.underline;
    let add_strike = wanted.strike && !active.strike;
    if !add_underline && !add_strike {
        return Some(());
    }
    let doc = dom.node_document(typed).ok()?;
    if dom.document_data(doc).ok()?.style_with_css {
        let parent = dom.parent_element(typed).ok()??;
        let span = if parent != host && editing::local(dom, parent) == "span" && dom.child_count(parent).ok()? == 1 {
            parent
        } else {
            let span = dom.create_element(doc, "span").ok()?;
            dom.insert_before(parent, span, Some(typed)).ok()?;
            dom.append_child(span, typed).ok()?;
            span
        };
        let mut style = DeclarationBlock::parse(dom.get_attribute(span, "style").ok()?.unwrap_or(""));
        let existing = style.value("text-decoration-line");
        let mut lines: Vec<_> = existing.split_whitespace().filter(|&v| v != "none").collect();
        if add_underline {
            lines.push("underline");
        }
        if add_strike {
            lines.push("line-through");
        }
        style.set("text-decoration-line", &lines.join(" "), false)?;
        dom.set_attribute(span, "style", &style.css_text()).ok()?;
    } else {
        for (needed, tag) in [(add_underline, "u"), (add_strike, "strike")] {
            if needed {
                let parent = dom.parent_element(typed).ok()??;
                let el = dom.create_element(doc, tag).ok()?;
                dom.insert_before(parent, el, Some(typed)).ok()?;
                dom.append_child(el, typed).ok()?;
            }
        }
    }
    Some(())
}

/// An authored line on a semantic element replaces its UA decoration. Isolate
/// the selection before translating its effective lines into editing markup.
pub(super) fn change_selected(
    page: &std::rc::Rc<PageDom>, host: NodeId, start: super::Point, end: super::Point, tag: &str, input_type: &str,
) -> bool {
    let dom = page.dom.borrow();
    let selected = super::inline_texts(page, &dom, host, start, end);
    let [text] = selected.as_slice() else { return false };
    let Ok(Some(carrier)) = dom.parent_element(*text) else { return false };
    let name = editing::local(&dom, carrier);
    if carrier == host || !matches!(name.as_str(), "s" | "strike" | "u" | "span" | "del" | "ins") { return false; }
    let inline_style = dom.get_attribute(carrier, "style").ok().flatten().unwrap_or("");
    let style = DeclarationBlock::parse(inline_style);
    let authored = style.value("text-decoration-line");
    let computed = Lines::parse(&page.layout().computed_style_value(&dom, carrier, "text-decoration-line"));
    // Removing an override can leave a semantic U or S with an empty style
    // attribute. Its UA line then supplies the starting state for a repeat.
    // Plain <s>/<strike>/<u>/<del>/<ins> or styled-by-class <span> without
    // inline style only enter this path in CSS mode when the entire text child
    // is selected to toggle the opposite line cleanly.
    let css = dom.document_data(page.document()).is_ok_and(|d| d.style_with_css);
    let whole_plain = inline_style.trim().is_empty()
        && css
        && dom.prev_sibling(*text).ok().flatten().is_none()
        && dom.next_sibling(*text).ok().flatten().is_none()
        && start.1 == 0
        && end.1 == editing::len(&dom, *text)
        && ((tag == "u" && (matches!(name.as_str(), "s" | "strike" | "del") || (name == "span" && computed.strike && !computed.underline)))
            || (tag == "strike" && (matches!(name.as_str(), "u" | "ins") || (name == "span" && computed.underline && !computed.strike))));
    if authored.is_empty() && ((name == "span" && !whole_plain) || (!inline_style.trim().is_empty() && !whole_plain) || (inline_style.trim().is_empty() && !whole_plain && !dom.has_attribute(carrier, "style").unwrap_or(false))) { return false; }
    let mut wanted = computed;
    let had_authored = Lines::parse(&authored);
    wanted.toggle(tag);
    let had_style_attr = dom.has_attribute(carrier, "style").unwrap_or(false);
    let backward = editing::selection(page).is_some_and(|(anchor, _)| anchor == end);
    drop(dom);
    editing::apply_edit(page, host, input_type, None, None, |page| {
        let mut dom = page.dom.borrow_mut();
        let texts = super::split_texts(&mut dom, selected, start, end);
        let text = texts[0];
        let mut points = [(text, 0), (text, editing::len(&dom, text))];
        let Ok(doc) = dom.node_document(text) else { return };
        let css = dom.document_data(doc).is_ok_and(|d| d.style_with_css);
        let removing = (tag == "u" && !wanted.underline) || (tag == "strike" && !wanted.strike);
        let has_siblings = dom.prev_sibling(text).ok().flatten().is_some()
            || dom.next_sibling(text).ok().flatten().is_some();
        // When removing an authored line from a partial slice of a multi-line span/s/u,
        // update the outer carrier for the remaining lines and push the removed line down
        // onto the unselected siblings.
        if removing && has_siblings {
            let mut style = style;
            style.remove("text-decoration-line");
            style.remove("text-decoration-style");
            style.remove("text-decoration-color");
            style.remove("text-decoration-thickness");
            let mut outer_lines = Vec::new();
            if had_authored.underline && wanted.underline { outer_lines.push("underline"); }
            if authored.split_ascii_whitespace().any(|v| v == "overline") { outer_lines.push("overline"); }
            if had_authored.strike && wanted.strike { outer_lines.push("line-through"); }
            if !outer_lines.is_empty() { style.set("text-decoration", &outer_lines.join(" "), false); }
            if style.is_empty() { let _ = dom.remove_attribute(carrier, "style"); }
            else { let _ = dom.set_attribute(carrier, "style", &style.css_text()); }
            let siblings: Vec<NodeId> = dom.children(carrier).into_iter().flatten().collect();
            for sib in siblings {
                if sib == text { continue; }
                let wrapper_tag = if css { "span" } else if tag == "u" { "u" } else { "strike" };
                if let Ok(el) = dom.create_element(doc, wrapper_tag) {
                    if css {
                        let prop = if tag == "u" { "underline" } else { "line-through" };
                        let _ = dom.set_attribute(el, "style", &format!("text-decoration: {prop};"));
                    }
                    let _ = dom.insert_before(carrier, el, Some(sib));
                    let _ = dom.append_child(el, sib);
                }
            }
            if dom.attributes(carrier).is_ok_and(|attrs| attrs.is_empty()) {
                super::indentation::unwrap(&mut dom, carrier, &mut points);
            }
            drop(dom);
            super::select_texts(page, &texts, backward);
            return;
        }
        // When adding a line onto a partial slice inside an element we should not split
        // (anything except `<s style="...">` receiving strikethrough), let format_inline wrap inside it.
        if !removing && has_siblings && !(name == "s" && tag == "strike") {
            drop(dom);
            // Fall through after `apply_edit`? Too late here — do the wrap directly inside `carrier`.
            let mut dom = page.dom.borrow_mut();
            let wrap_tag = if css { "span" } else { tag };
            if let Ok(el) = dom.create_element(doc, wrap_tag) {
                if css {
                    let prop = if tag == "u" { "underline" } else { "line-through" };
                    let _ = dom.set_attribute(el, "style", &format!("text-decoration: {prop};"));
                }
                let _ = dom.insert_before(carrier, el, Some(text));
                let _ = dom.append_child(el, text);
            }
            drop(dom);
            super::select_texts(page, &texts, backward);
            return;
        }
        let Some(parent) = dom.parent_element(carrier).ok().flatten() else { return };
        let Some(middle) = super::alignment::split_edge(&mut dom, parent, text, false, &mut points) else { return };
        super::alignment::split_edge(&mut dom, parent, text, true, &mut points);
        // When adding a line in legacy mode or adding underline onto `<u style="text-decoration:line-through">`,
        // keep the authored carrier intact and wrap `middle` outside it.
        if !removing && (!css || (name == "u" && tag == "u")) && !(name == "s" && tag == "strike") {
            let wrap_tag = if css { "span" } else { tag };
            if let Ok(el) = dom.create_element(doc, wrap_tag) {
                if css {
                    let prop = if tag == "u" { "underline" } else { "line-through" };
                    let _ = dom.set_attribute(el, "style", &format!("text-decoration: {prop};"));
                }
                let _ = dom.insert_before(parent, el, Some(middle));
                let _ = dom.append_child(el, middle);
            }
            drop(dom);
            super::select_texts(page, &texts, backward);
            return;
        }
        let keep_authored = removing;
        let mut style = style;
        style.remove("text-decoration-line");
        style.remove("text-decoration-style");
        style.remove("text-decoration-color");
        style.remove("text-decoration-thickness");
        let mut lines = Vec::new();
        if name == "span" && authored.is_empty() {
            if tag == "u" && wanted.underline { lines.push("underline"); }
            if tag == "strike" && wanted.strike { lines.push("line-through"); }
        } else {
            if wanted.underline && (css || (keep_authored && had_authored.underline)) { lines.push("underline"); }
            if authored.split_ascii_whitespace().any(|v| v == "overline") { lines.push("overline"); }
            if wanted.strike && (css || (keep_authored && had_authored.strike)) { lines.push("line-through"); }
        }
        let ua = match name.as_str() {
            "s" | "strike" | "del" => Lines { strike: true, ..Lines::default() },
            "u" | "ins" => Lines { underline: true, ..Lines::default() },
            _ => Lines::default(),
        };
        if !matches!(name.as_str(), "span" | "del" | "ins") && wanted == ua {
            if style.is_empty() { let _ = dom.remove_attribute(middle, "style"); }
            else { let _ = dom.set_attribute(middle, "style", &style.css_text()); }
            drop(dom);
            super::select_texts(page, &texts, backward);
            return;
        }
        let prop = if name == "s" && had_style_attr && tag == "strike" { "text-decoration-line" } else { "text-decoration" };
        if !lines.is_empty() { style.set(prop, &lines.join(" "), false); }
        if style.is_empty() { let _ = dom.remove_attribute(middle, "style"); }
        else { let _ = dom.set_attribute(middle, "style", &style.css_text()); }
        if dom.attributes(middle).is_ok_and(|attrs| attrs.is_empty()) {
            super::indentation::unwrap(&mut dom, middle, &mut points);
        } else if !matches!(name.as_str(), "span" | "del" | "ins") {
            super::indentation::rename(&mut dom, middle, "span", &mut points);
        }
        if !css {
            for (needed, name, has_authored) in [
                (wanted.underline, "u", keep_authored && had_authored.underline),
                (wanted.strike, "strike", keep_authored && had_authored.strike),
            ] {
                if needed && !has_authored {
                    let Ok(Some(parent)) = dom.parent_element(text) else { return };
                    let Ok(el) = dom.create_element(doc, name) else { return };
                    let _ = dom.insert_before(parent, el, Some(text));
                    let _ = dom.append_child(el, text);
                }
            }
        }
        drop(dom);
        super::select_texts(page, &texts, backward);
    });
    true
}
