//! EditContext API (https://w3c.github.io/edit-context/):
//! `EditContext`, `TextFormat`, `TextUpdateEvent`, `TextFormatUpdateEvent`,
//! `CharacterBoundsUpdateEvent`, and `HTMLElement.prototype.editContext`.

use std::cell::RefCell;
use std::rc::Rc;

use pyro_dom::events::TargetKey;
use pyro_dom::NodeId;
use pyro_js::{ClassDef, JsClass, JsError, JsResult, NoParent, Object, Persistent, Scope, Value};
use rustc_hash::FxHashMap;

use crate::event::{Event, EventCore, EventData, EventInterface};
use crate::node::wrap_node;
use crate::page::PageDom;
use crate::target::{page_of, EventTarget, EventTargetData};
use crate::util::*;

/// Payload of a `TextUpdateEvent`.
#[derive(Clone, Debug, Default)]
pub struct TextUpdateFields {
    pub update_range_start: u32,
    pub update_range_end: u32,
    pub text: String,
    pub selection_start: u32,
    pub selection_end: u32,
    pub composition_start: u32,
    pub composition_end: u32,
}

/// Shared state of one `EditContext` instance.
pub(crate) struct EditContextState {
    pub text: String,
    pub selection_start: u32,
    pub selection_end: u32,
    pub character_bounds_range_start: u32,
    pub character_bounds: Vec<(f64, f64, f64, f64)>,
    pub attached: Option<(Rc<PageDom>, NodeId)>,
    pub target_key: TargetKey,
    pub owner_page: Rc<PageDom>,
}

pub struct EditContextData {
    pub target: EventTargetData,
    pub state: Rc<RefCell<EditContextState>>,
}

type AttachKey = (usize, NodeId);

#[inline]
fn dom_key(dom: &pyro_dom::Dom) -> usize {
    dom as *const pyro_dom::Dom as usize
}

#[inline]
fn page_key(page: &PageDom) -> usize {
    page.dom.as_ptr() as usize
}

thread_local! {
    /// Active `(Dom ptr, HTMLElement) -> (EditContextState, JS EditContext wrapper)`
    /// associations on the browser thread. Keyed by `(Dom ptr, NodeId)` so `NodeId`
    /// arena indices from separate documents never collide, and cleaned up on
    /// [`release_document`] when a `PageDom` is disposed.
    static ATTACHED: RefCell<FxHashMap<AttachKey, (Rc<RefCell<EditContextState>>, Persistent)>> =
        RefCell::new(FxHashMap::default());
}

pub(crate) fn release_document(page: &PageDom) {
    let dk = page_key(page);
    let drop_all = Rc::strong_count(&page.dom) <= 1;
    let pid = page.id();
    ATTACHED.with(|m| {
        m.borrow_mut().retain(|&(k, _), (st, _)| {
            if k != dk {
                return true;
            }
            let same_page = drop_all
                || st.borrow().attached.as_ref().is_some_and(|(p, _)| p.id() == pid);
            if same_page {
                st.borrow_mut().attached = None;
                false
            } else {
                true
            }
        });
    });
}

pub(crate) fn thread_leftover() -> Option<&'static str> {
    ATTACHED.with(|m| m.borrow_mut().clear());
    None
}

/// Whether `el` in `dom` currently has an attached `EditContext`.
pub(crate) fn has_edit_context(dom: &pyro_dom::Dom, el: NodeId) -> bool {
    let key = (dom_key(dom), el);
    ATTACHED.with(|m| m.borrow().contains_key(&key))
}

/// Returns the active `EditContext` host governing `node` per EditContext
/// inheritability rules (outermost editable host wins unless `contenteditable="false"`
/// resets inheritance; text-entry controls never inherit a parent `EditContext`).
pub(crate) fn effective_host(dom: &pyro_dom::Dom, node: NodeId) -> Option<NodeId> {
    let start = if dom.node_type(node).ok() == Some(pyro_dom::NodeType::Element) {
        node
    } else {
        dom.parent_element(node).ok().flatten()?
    };
    if crate::editing::is_text_entry_control(dom, start) {
        return None;
    }
    enum Winner {
        EditContext(NodeId),
        ContentEditable,
    }
    let mut winner = None;
    let mut cur = Some(start);
    while let Some(c) = cur {
        let ed = crate::editing::editable_attr(dom, c);
        if c != start && ed == Some(false) {
            break;
        }
        if has_edit_context(dom, c) {
            winner = Some(Winner::EditContext(c));
        } else if ed == Some(true) {
            winner = Some(Winner::ContentEditable);
        }
        if ed == Some(false) {
            break;
        }
        cur = dom.parent_element(c).ok().flatten();
    }
    match winner {
        Some(Winner::EditContext(ec)) => Some(ec),
        _ => None,
    }
}

/// HTML elements permitted to have an `editContext` (EditContext §5: same set as
/// `attachShadow()` plus `canvas`, plus autonomous custom elements).
fn allows_edit_context(page: &PageDom, el: NodeId) -> bool {
    let dom = page.dom.borrow();
    let Ok(e) = dom.element(el) else { return false };
    if !e.is_html() {
        return false;
    }
    let tag = &*e.name.local;
    tag.contains('-')
        || matches!(
            tag,
            "article"
                | "aside"
                | "blockquote"
                | "body"
                | "canvas"
                | "div"
                | "footer"
                | "h1"
                | "h2"
                | "h3"
                | "h4"
                | "h5"
                | "h6"
                | "header"
                | "main"
                | "nav"
                | "p"
                | "section"
                | "span"
        )
}

/// `HTMLElement.prototype.editContext` getter.
pub(crate) fn get_element_edit_context<'s>(s: &Scope<'s>, page: &PageDom, el: NodeId) -> JsResult<Value<'s>> {
    let key = (page_key(page), el);
    ATTACHED.with(|m| {
        let map = m.borrow();
        match map.get(&key) {
            Some((_, obj)) => Ok(obj.get(s)),
            None => Ok(s.null()),
        }
    })
}

/// `HTMLElement.prototype.editContext` setter.
pub(crate) fn set_element_edit_context<'s>(
    s: &Scope<'s>,
    page: &Rc<PageDom>,
    el: NodeId,
    val: Value<'s>,
) -> JsResult<()> {
    let key = (page_key(page), el);
    if val.is_null() || val.is_undefined() {
        if val.is_undefined() {
            return Err(JsError::Type(
                "Failed to set the 'editContext' property on 'HTMLElement': Failed to convert value to 'EditContext'."
                    .into(),
            ));
        }
        ATTACHED.with(|m| {
            if let Some((old_state, _)) = m.borrow_mut().remove(&key) {
                old_state.borrow_mut().attached = None;
            }
        });
        return Ok(());
    }
    let Some(ec) = s.unwrap::<EditContext>(val) else {
        return Err(JsError::Type(
            "Failed to set the 'editContext' property on 'HTMLElement': Failed to convert value to 'EditContext'."
                .into(),
        ));
    };
    if !allows_edit_context(page, el) {
        return Err(JsError::dom(
            "NotSupportedError",
            "Failed to set the 'editContext' property on 'HTMLElement': This element does not support EditContext.",
        ));
    }
    {
        let st = ec.state.borrow();
        if let Some((prev_page, prev_el)) = &st.attached {
            if page_key(prev_page) == key.0 && *prev_el == el {
                return Ok(());
            }
            return Err(JsError::dom(
                "NotSupportedError",
                "Failed to set the 'editContext' property on 'HTMLElement': The EditContext is already associated with another element.",
            ));
        }
    }
    let state = ec.state.clone();
    let persisted = Persistent::new(s, val);
    ATTACHED.with(|m| {
        let mut map = m.borrow_mut();
        if let Some((old_state, _)) = map.remove(&key) {
            old_state.borrow_mut().attached = None;
        }
        state.borrow_mut().attached = Some((page.clone(), el));
        map.insert(key, (state, persisted));
    });
    Ok(())
}

/// Fires a cancelable `beforeinput` event on `el` for an `EditContext` edit.
/// Returns `true` if the edit should proceed (not prevented).
fn fire_edit_context_beforeinput(
    page: &Rc<PageDom>,
    el: NodeId,
    input_type: &str,
    data: Option<&str>,
    include_target_range: bool,
) -> bool {
    let key = match page.dom.borrow().node_key(el) {
        Some(k) => k,
        None => return false,
    };
    let ev = EventCore::trusted(page, EventInterface::InputEvent, "beforeinput", true, true);
    ev.state.borrow_mut().composed = true;
    {
        let mut f = ev.fields.borrow_mut();
        f.input_type = input_type.to_owned();
        f.data = data.map(str::to_owned);
        if include_target_range {
            let is_canvas = page
                .dom
                .borrow()
                .element(el)
                .is_ok_and(|e| e.is_html() && &*e.name.local == "canvas");
            if !is_canvas {
                if let Ok(range) = crate::range::StaticRangeData::from_points(page, (el, 0), (el, 0)) {
                    f.editing_range = Some(Box::new((key, range)));
                }
            }
        }
    }
    crate::target::fire(page, key, &ev)
}

fn replace_utf16_range(text: &str, start_u16: u32, end_u16: u32, replacement: &str) -> (String, u32, u32, u32) {
    let units: Vec<u16> = text.encode_utf16().collect();
    let len = units.len() as u32;
    let lo = start_u16.min(end_u16).min(len);
    let hi = start_u16.max(end_u16).min(len);
    let repl_units: Vec<u16> = replacement.encode_utf16().collect();
    let mut out = Vec::with_capacity(units.len() - (hi - lo) as usize + repl_units.len());
    out.extend_from_slice(&units[..lo as usize]);
    out.extend_from_slice(&repl_units);
    out.extend_from_slice(&units[hi as usize..]);
    let new_caret = lo + repl_units.len() as u32;
    (String::from_utf16_lossy(&out), lo, hi, new_caret)
}

fn dispatch_text_update(state: &EditContextState, fields: TextUpdateFields) {
    let ev = EventCore::trusted(
        &state.owner_page,
        EventInterface::TextUpdateEvent,
        "textupdate",
        false,
        false,
    );
    ev.fields.borrow_mut().text_update = Some(fields);
    crate::target::fire(&state.owner_page, state.target_key, &ev);
}

fn insert_with_input_type(page: &Rc<PageDom>, el: NodeId, text: &str, input_type: &str) -> bool {
    let Some(ec) = effective_host(&page.dom.borrow(), el) else {
        return false;
    };
    let key = (page_key(page), ec);
    let Some(state_rc) = ATTACHED.with(|m| m.borrow().get(&key).map(|(st, _)| st.clone())) else {
        return false;
    };
    if !fire_edit_context_beforeinput(page, ec, input_type, Some(text), true) {
        return true;
    }
    // Re-check attachment after beforeinput handler ran.
    if !has_edit_context(&page.dom.borrow(), ec) {
        return true;
    }
    let fields = {
        let mut st = state_rc.borrow_mut();
        let (new_text, lo, hi, new_caret) = replace_utf16_range(&st.text, st.selection_start, st.selection_end, text);
        st.text = new_text;
        st.selection_start = new_caret;
        st.selection_end = new_caret;
        TextUpdateFields {
            update_range_start: lo,
            update_range_end: hi,
            text: text.to_owned(),
            selection_start: new_caret,
            selection_end: new_caret,
            composition_start: 0,
            composition_end: 0,
        }
    };
    dispatch_text_update(&state_rc.borrow(), fields);
    true
}

/// Handles text insertion (typing / `Input.insertText`) on a focused element with an `EditContext`.
pub(crate) fn handle_text_input(page: &Rc<PageDom>, el: NodeId, text: &str) -> bool {
    insert_with_input_type(page, el, text, "insertText")
}

/// Handles pasting plain text into an element governed by an `EditContext`.
pub(crate) fn handle_paste(page: &Rc<PageDom>, el: NodeId, text: &str) -> bool {
    insert_with_input_type(page, el, text, "insertFromPaste")
}

/// Handles user undo (`backward = true`) or redo (`backward = false`) in an `EditContext`:
/// fires `beforeinput` without mutating `EditContext` text.
pub(crate) fn handle_history(page: &Rc<PageDom>, el: NodeId, backward: bool) -> bool {
    let Some(ec) = effective_host(&page.dom.borrow(), el) else {
        return false;
    };
    let input_type = if backward { "historyUndo" } else { "historyRedo" };
    fire_edit_context_beforeinput(page, ec, input_type, None, false);
    true
}

/// Handles `Backspace` (`backward = true`) or `Delete` (`backward = false`) on a focused
/// element with an `EditContext`.
pub(crate) fn handle_delete(page: &Rc<PageDom>, el: NodeId, backward: bool) -> bool {
    let Some(ec) = effective_host(&page.dom.borrow(), el) else {
        return false;
    };
    let key = (page_key(page), ec);
    let Some(state_rc) = ATTACHED.with(|m| m.borrow().get(&key).map(|(st, _)| st.clone())) else {
        return false;
    };
    let input_type = if backward { "deleteContentBackward" } else { "deleteContentForward" };
    if !fire_edit_context_beforeinput(page, ec, input_type, None, false) {
        return true;
    }
    if !has_edit_context(&page.dom.borrow(), ec) {
        return true;
    }
    let fields = {
        let mut st = state_rc.borrow_mut();
        let u16_len = st.text.encode_utf16().count() as u32;
        let (mut lo, mut hi) = if st.selection_start <= st.selection_end {
            (st.selection_start.min(u16_len), st.selection_end.min(u16_len))
        } else {
            (st.selection_end.min(u16_len), st.selection_start.min(u16_len))
        };
        if lo == hi {
            if backward {
                if lo == 0 {
                    return true;
                }
                lo -= 1;
            } else {
                if hi >= u16_len {
                    return true;
                }
                hi += 1;
            }
        }
        let (new_text, lo, hi, new_caret) = replace_utf16_range(&st.text, lo, hi, "");
        st.text = new_text;
        st.selection_start = new_caret;
        st.selection_end = new_caret;
        TextUpdateFields {
            update_range_start: lo,
            update_range_end: hi,
            text: String::new(),
            selection_start: new_caret,
            selection_end: new_caret,
            composition_start: 0,
            composition_end: 0,
        }
    };
    dispatch_text_update(&state_rc.borrow(), fields);
    true
}

/// Converts a `DOMRectInit` object to `(x, y, width, height)`, throwing `TypeError`
/// if `v` is not an object (as required by WebIDL dictionary conversion for required args).
fn parse_dom_rect_init(v: Value<'_>, what: &str) -> JsResult<(f64, f64, f64, f64)> {
    let Some(o) = v.as_object() else {
        return Err(JsError::Type(format!("{what}: The provided value is not of type 'DOMRectInit'.").into()));
    };
    let read = |name: &str| -> JsResult<f64> {
        let prop = o.get(name)?;
        if prop.is_undefined() {
            Ok(0.0)
        } else {
            prop.to_number()
        }
    };
    Ok((read("x")?, read("y")?, read("width")?, read("height")?))
}

fn make_dom_rect<'s>(s: &Scope<'s>, (x, y, w, h): (f64, f64, f64, f64)) -> JsResult<Value<'s>> {
    if let Some(ctor) = s.global().get("DOMRect")?.as_object() {
        return Ok(ctor.construct(&[s.number(x), s.number(y), s.number(w), s.number(h)])?.value());
    }
    let o = s.object();
    o.set("x", s.number(x))?;
    o.set("y", s.number(y))?;
    o.set("width", s.number(w))?;
    o.set("height", s.number(h))?;
    Ok(o.value())
}

pub struct EditContext;
impl JsClass for EditContext {
    const NAME: &'static str = "EditContext";
    type Data = EditContextData;
    type Parent = EventTarget;
    fn define(def: &mut ClassDef<Self>) {
        def.upcast(|d: &EditContextData| &d.target);
        def.constructor(0, |s, nt, a| {
            let page = page_of(s)?;
            let mut text = String::new();
            let mut selection_start = 0u32;
            let mut selection_end = 0u32;
            let init = a.get(0);
            if !init.is_undefined() && !init.is_null() {
                let Some(o) = init.as_object() else {
                    return Err(JsError::Type(
                        "Failed to construct 'EditContext': The provided value is not of type 'EditContextInit'."
                            .into(),
                    ));
                };
                let tv = o.get("text")?;
                if !tv.is_undefined() {
                    text = dom_string(tv)?;
                }
                let ss = o.get("selectionStart")?;
                if !ss.is_undefined() {
                    selection_start = to_u32(ss)?;
                }
                let se = o.get("selectionEnd")?;
                if !se.is_undefined() {
                    selection_end = to_u32(se)?;
                }
            }
            let target = EventTargetData::new(&page);
            let identity = target.wrapper_identity();
            let state = Rc::new(RefCell::new(EditContextState {
                text,
                selection_start,
                selection_end,
                character_bounds_range_start: 0,
                character_bounds: Vec::new(),
                attached: None,
                target_key: target.key,
                owner_page: page,
            }));
            s.wrap_new::<EditContext>(EditContextData { target, state }, nt, identity)
        });
        def.getter("text", |s, d| Ok(s.string(&d.state.borrow().text)));
        def.getter("selectionStart", |s, d| Ok(s.number(d.state.borrow().selection_start as f64)));
        def.getter("selectionEnd", |s, d| Ok(s.number(d.state.borrow().selection_end as f64)));
        def.getter("characterBoundsRangeStart", |s, d| {
            Ok(s.number(d.state.borrow().character_bounds_range_start as f64))
        });
        def.method("updateText", 3, |s, d, a| {
            a.require(3, "EditContext.updateText")?;
            let r_start = to_u32(a.get(0))?;
            let r_end = to_u32(a.get(1))?;
            let text = dom_string(a.get(2))?;
            let mut st = d.state.borrow_mut();
            let (new_text, _, _, _) = replace_utf16_range(&st.text, r_start, r_end, &text);
            st.text = new_text;
            Ok(s.undefined())
        });
        def.method("updateSelection", 2, |s, d, a| {
            a.require(2, "EditContext.updateSelection")?;
            let start = to_u32(a.get(0))?;
            let end = to_u32(a.get(1))?;
            let mut st = d.state.borrow_mut();
            let len = st.text.encode_utf16().count() as u32;
            st.selection_start = start.min(len);
            st.selection_end = end.min(len);
            Ok(s.undefined())
        });
        def.method("updateControlBounds", 1, |s, _d, a| {
            a.require(1, "EditContext.updateControlBounds")?;
            let _ = parse_dom_rect_init(a.get(0), "Failed to execute 'updateControlBounds' on 'EditContext'")?;
            Ok(s.undefined())
        });
        def.method("updateSelectionBounds", 1, |s, _d, a| {
            a.require(1, "EditContext.updateSelectionBounds")?;
            let _ = parse_dom_rect_init(a.get(0), "Failed to execute 'updateSelectionBounds' on 'EditContext'")?;
            Ok(s.undefined())
        });
        def.method("updateCharacterBounds", 2, |s, d, a| {
            a.require(2, "EditContext.updateCharacterBounds")?;
            let range_start = to_u32(a.get(0))?;
            let seq = a.get(1);
            let Some(arr) = seq.as_object() else {
                return Err(JsError::Type(
                    "Failed to execute 'updateCharacterBounds' on 'EditContext': parameter 2 is not iterable.".into(),
                ));
            };
            // Check iterable (Symbol.iterator).
            let symbol_obj = s.global().get("Symbol")?.as_object().ok_or_else(|| {
                JsError::Type("Symbol is unavailable.".into())
            })?;
            let iter_sym = symbol_obj.get("iterator")?;
            let iter_fn = arr.get_key(iter_sym)?.as_object().ok_or_else(|| {
                JsError::Type(
                    "Failed to execute 'updateCharacterBounds' on 'EditContext': parameter 2 is not iterable.".into(),
                )
            })?;
            let iter = iter_fn.call(Some(arr), &[])?.as_object().ok_or_else(|| {
                JsError::Type("Failed to execute 'updateCharacterBounds' on 'EditContext': iterator is not an object.".into())
            })?;
            let next_fn = iter.get("next")?.as_object().ok_or_else(|| {
                JsError::Type("Failed to execute 'updateCharacterBounds' on 'EditContext': iterator has no next().".into())
            })?;
            let mut rects = Vec::new();
            loop {
                let step = next_fn.call(Some(iter), &[])?.as_object().ok_or_else(|| {
                    JsError::Type("Iterator result is not an object.".into())
                })?;
                if step.get("done")?.to_bool() {
                    break;
                }
                let item = step.get("value")?;
                rects.push(parse_dom_rect_init(item, "Failed to execute 'updateCharacterBounds' on 'EditContext'")?);
            }
            let mut st = d.state.borrow_mut();
            st.character_bounds_range_start = range_start;
            st.character_bounds = rects;
            Ok(s.undefined())
        });
        def.method("attachedElements", 0, |s, d, _a| {
            let st = d.state.borrow();
            match &st.attached {
                Some((attached_page, el)) => {
                    let wrapped = wrap_node(s, attached_page, *el)?.value();
                    Ok(s.array(&[wrapped])?.value())
                }
                None => Ok(s.array(&[])?.value()),
            }
        });
        def.method("characterBounds", 0, |s, d, _a| {
            let bounds = d.state.borrow().character_bounds.clone();
            let mut vals = pyro_js::RootedVec::new();
            for rect in bounds {
                let r = make_dom_rect(s, rect)?;
                vals.push(s, r);
            }
            Ok(s.array(&vals.iter(s).collect::<Vec<_>>())?.value())
        });
        def.accessor(
            "ontextupdate",
            |s, d| crate::target::event_handler(s, &d.target, "textupdate"),
            |s, d, v| crate::target::set_event_handler(s, &d.target, "textupdate", v),
        );
        def.accessor(
            "ontextformatupdate",
            |s, d| crate::target::event_handler(s, &d.target, "textformatupdate"),
            |s, d, v| crate::target::set_event_handler(s, &d.target, "textformatupdate", v),
        );
        def.accessor(
            "oncharacterboundsupdate",
            |s, d| crate::target::event_handler(s, &d.target, "characterboundsupdate"),
            |s, d, v| crate::target::set_event_handler(s, &d.target, "characterboundsupdate", v),
        );
        def.accessor(
            "oncompositionstart",
            |s, d| crate::target::event_handler(s, &d.target, "compositionstart"),
            |s, d, v| crate::target::set_event_handler(s, &d.target, "compositionstart", v),
        );
        def.accessor(
            "oncompositionend",
            |s, d| crate::target::event_handler(s, &d.target, "compositionend"),
            |s, d, v| crate::target::set_event_handler(s, &d.target, "compositionend", v),
        );
    }
}

pub struct TextFormatData {
    pub range_start: u32,
    pub range_end: u32,
    pub underline_style: String,
    pub underline_thickness: String,
}

pub struct TextFormat;
impl JsClass for TextFormat {
    const NAME: &'static str = "TextFormat";
    type Data = TextFormatData;
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(0, |s, nt, a| {
            let mut range_start = 0u32;
            let mut range_end = 0u32;
            let mut underline_style = "none".to_owned();
            let mut underline_thickness = "none".to_owned();
            let init = a.get(0);
            if !init.is_undefined() && !init.is_null() {
                let Some(o) = init.as_object() else {
                    return Err(JsError::Type(
                        "Failed to construct 'TextFormat': The provided value is not of type 'TextFormatInit'."
                            .into(),
                    ));
                };
                let rs = o.get("rangeStart")?;
                if !rs.is_undefined() {
                    range_start = to_u32(rs)?;
                }
                let re = o.get("rangeEnd")?;
                if !re.is_undefined() {
                    range_end = to_u32(re)?;
                }
                let us = o.get("underlineStyle")?;
                if !us.is_undefined() {
                    let v = dom_string(us)?;
                    if !matches!(v.as_str(), "none" | "solid" | "dotted" | "dashed" | "wavy") {
                        return Err(JsError::Type(
                            format!("Failed to construct 'TextFormat': The provided value '{v}' is not a valid enum value of type UnderlineStyle.").into(),
                        ));
                    }
                    underline_style = v;
                }
                let ut = o.get("underlineThickness")?;
                if !ut.is_undefined() {
                    let v = dom_string(ut)?;
                    if !matches!(v.as_str(), "none" | "thin" | "thick") {
                        return Err(JsError::Type(
                            format!("Failed to construct 'TextFormat': The provided value '{v}' is not a valid enum value of type UnderlineThickness.").into(),
                        ));
                    }
                    underline_thickness = v;
                }
            }
            s.wrap_new::<TextFormat>(
                TextFormatData { range_start, range_end, underline_style, underline_thickness },
                nt,
                None,
            )
        });
        def.getter("rangeStart", |s, d| Ok(s.number(d.range_start as f64)));
        def.getter("rangeEnd", |s, d| Ok(s.number(d.range_end as f64)));
        def.getter("underlineStyle", |s, d| Ok(s.string(&d.underline_style)));
        def.getter("underlineThickness", |s, d| Ok(s.string(&d.underline_thickness)));
    }
}

fn fill_text_update(_s: &Scope<'_>, f: &mut crate::event::EventFields, init: Option<Object<'_>>) -> JsResult<()> {
    let mut tu = TextUpdateFields::default();
    if let Some(o) = init {
        let u = |k: &str| -> JsResult<u32> {
            let v = o.get(k)?;
            if v.is_undefined() { Ok(0) } else { to_u32(v) }
        };
        tu.update_range_start = u("updateRangeStart")?;
        tu.update_range_end = u("updateRangeEnd")?;
        let tv = o.get("text")?;
        if !tv.is_undefined() {
            tu.text = dom_string(tv)?;
        }
        tu.selection_start = u("selectionStart")?;
        tu.selection_end = u("selectionEnd")?;
        tu.composition_start = u("compositionStart")?;
        tu.composition_end = u("compositionEnd")?;
    }
    f.text_update = Some(tu);
    Ok(())
}

pub struct TextUpdateEvent;
impl JsClass for TextUpdateEvent {
    const NAME: &'static str = "TextUpdateEvent";
    type Data = EventData;
    type Parent = Event;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(1, |s, nt, a| {
            crate::event::construct::<TextUpdateEvent>(s, nt, a, EventInterface::TextUpdateEvent, fill_text_update)
        });
        def.getter("updateRangeStart", |s, e| {
            Ok(s.number(e.fields.borrow().text_update.as_ref().map_or(0, |t| t.update_range_start) as f64))
        });
        def.getter("updateRangeEnd", |s, e| {
            Ok(s.number(e.fields.borrow().text_update.as_ref().map_or(0, |t| t.update_range_end) as f64))
        });
        def.getter("text", |s, e| {
            Ok(s.string(e.fields.borrow().text_update.as_ref().map_or("", |t| t.text.as_str())))
        });
        def.getter("selectionStart", |s, e| {
            Ok(s.number(e.fields.borrow().text_update.as_ref().map_or(0, |t| t.selection_start) as f64))
        });
        def.getter("selectionEnd", |s, e| {
            Ok(s.number(e.fields.borrow().text_update.as_ref().map_or(0, |t| t.selection_end) as f64))
        });
        def.getter("compositionStart", |s, e| {
            Ok(s.number(e.fields.borrow().text_update.as_ref().map_or(0, |t| t.composition_start) as f64))
        });
        def.getter("compositionEnd", |s, e| {
            Ok(s.number(e.fields.borrow().text_update.as_ref().map_or(0, |t| t.composition_end) as f64))
        });
    }
}

pub(crate) fn register(engine: &pyro_js::Engine) {
    engine.register::<EditContext>();
    engine.register::<TextFormat>();
    engine.register::<TextUpdateEvent>();
}
