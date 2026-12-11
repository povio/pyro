//! CDP input dispatch into the document's native event/default-action path.
use pyro_webapi::input::{
    self, DragData, DragItem, DragKind, KeyInput, KeyKind, Modifiers, MouseButton, MouseInput, MouseKind, TouchInput,
    TouchKind,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::rc::Rc;

use super::{EngineHost, Queued};
use crate::msg::{self, CdpError, CdpResult};
use crate::target::PageCommand;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct KeyParams {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    key: String,
    #[serde(default)]
    code: String,
    #[serde(default)]
    text: String,
    #[serde(default)]
    modifiers: u32,
    #[serde(default)]
    location: u32,
    #[serde(default)]
    windows_virtual_key_code: u32,
    #[serde(default)]
    auto_repeat: bool,
    /// macOS editing commands (Playwright sends them on macOS), run in
    /// place of the key's default action when handled.
    #[serde(default)]
    commands: Vec<String>,
    timestamp: Option<f64>,
    #[serde(default)]
    is_system_key: bool,
    #[serde(default)]
    is_keypad: bool,
    #[serde(default)]
    native_virtual_key_code: u32,
    #[serde(default)]
    key_identifier: String,
    unmodified_text: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MouseParams {
    #[serde(rename = "type")]
    kind: String,
    x: f64,
    y: f64,
    button: Option<String>,
    #[serde(default)]
    buttons: u16,
    #[serde(default)]
    click_count: u32,
    #[serde(default)]
    modifiers: u32,
    #[serde(default)]
    delta_x: f64,
    #[serde(default)]
    delta_y: f64,
    pointer_type: Option<String>,
    force: Option<f64>,
    #[serde(default)]
    tangential_pressure: f64,
    #[serde(default)]
    tilt_x: i32,
    #[serde(default)]
    tilt_y: i32,
    #[serde(default)]
    twist: u32,
    timestamp: Option<f64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TouchPointParams {
    x: f64,
    y: f64,
    radius_x: Option<f64>,
    radius_y: Option<f64>,
    rotation_angle: Option<f64>,
    force: Option<f64>,
    // Pen properties: range-checked as in Chrome, not reported by Touch.
    tangential_pressure: Option<f64>,
    tilt_x: Option<f64>,
    tilt_y: Option<f64>,
    twist: Option<f64>,
    id: Option<f64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TouchParams {
    #[serde(rename = "type")]
    kind: String,
    touch_points: Vec<TouchPointParams>,
    #[serde(default)]
    modifiers: u32,
    // `timestamp` is accepted and not used (events carry the page clock's).
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DragItemParams {
    mime_type: String,
    data: String,
    title: Option<String>,
    #[serde(rename = "baseURL")]
    base_url: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DragDataParams {
    items: Vec<DragItemParams>,
    #[serde(default)]
    files: Vec<String>,
    drag_operations_mask: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DragParams {
    #[serde(rename = "type")]
    kind: String,
    x: f64,
    y: f64,
    data: DragDataParams,
    #[serde(default)]
    modifiers: u32,
}

fn drag_data_json(data: &DragData) -> Value {
    let items: Vec<Value> = data
        .items
        .iter()
        .map(|i| {
            let mut item = json!({"mimeType": i.mime_type, "data": i.data});
            if let Some(title) = &i.title {
                item["title"] = json!(title);
            }
            if let Some(base) = &i.base_url {
                item["baseURL"] = json!(base);
            }
            item
        })
        .collect();
    json!({"data": {"items": items, "dragOperationsMask": data.drag_operations_mask}})
}

fn modifiers(bits: u32) -> CdpResult<Modifiers> {
    if bits > 15 {
        return Err(CdpError::invalid_params("Invalid modifier mask"));
    }
    Ok(Modifiers::from_cdp(bits))
}

impl EngineHost {
    pub(super) fn input_domain(&mut self, action: &str, cmd: &PageCommand<'_, '_>) -> CdpResult<Option<Value>> {
        let native_id = self.pages.get(&cmd.page).ok_or_else(|| CdpError::server("page is gone"))?.id;
        if action == "setInterceptDrags" {
            #[derive(Deserialize)]
            struct P {
                enabled: bool,
            }
            let enabled = cmd.command.params::<P>()?.enabled;
            self.pages.get_mut(&cmd.page).ok_or_else(|| CdpError::server("page is gone"))?.intercept_drags = enabled;
            self.collector.push(Queued::Frame(msg::empty_result_frame(cmd.command.id, Some(cmd.session_id))));
            return Ok(None);
        }
        let page = if matches!(action, "dispatchKeyEvent" | "insertText") {
            self.thread.browser.focused_frame(native_id).and_then(|frame| frame.page_dom)
        } else {
            self.thread.browser.page(native_id).and_then(|page| page.main_frame.page_dom.clone())
        }
        .ok_or_else(|| CdpError::server("input document bindings are unavailable"))?;
        let started = std::time::Instant::now();
        match action {
            "insertText" => {
                #[derive(Deserialize)]
                struct P {
                    text: String,
                }
                let p: P = cmd.command.params()?;
                input::insert_text(&page, &p.text);
            }
            "dispatchKeyEvent" => {
                let mut p: KeyParams = cmd.command.params()?;
                let kind = match p.kind.as_str() {
                    "keyDown" => KeyKind::KeyDown,
                    "rawKeyDown" => KeyKind::RawKeyDown,
                    "char" => KeyKind::Char,
                    "keyUp" => KeyKind::KeyUp,
                    _ => return Err(CdpError::invalid_params("Invalid key event type")),
                };
                if p.location > 3 || p.windows_virtual_key_code > 255 {
                    return Err(CdpError::invalid_params("Invalid key location or virtual code"));
                }
                if p.is_keypad {
                    if p.location != 0 && p.location != 3 {
                        return Err(CdpError::invalid_params("Keypad conflicts with key location"));
                    }
                    p.location = 3;
                }
                // Playwright on macOS attaches the editing commands its table
                // derives from the key (e.g. ArrowRight -> ["moveRight"],
                // Meta+KeyC -> ["copy"], Alt+Backspace ->
                // ["deleteWordBackward"]). The handled ones run in place of
                // the key's default action, as in Chromium; for the others
                // (scrolling, cancelOperation, ...) the key's own default
                // action runs.
                if p.timestamp.is_some()
                    || p.is_system_key
                    || p.native_virtual_key_code != 0
                    || !p.key_identifier.is_empty()
                    || p.unmodified_text.as_ref().is_some_and(|text| *text != p.text)
                {
                    return Err(CdpError::unsupported("Input timestamps, system keys or alternate key metadata"));
                }
                let key = KeyInput {
                    key: p.key,
                    code: p.code,
                    text: p.text,
                    modifiers: modifiers(p.modifiers)?,
                    location: p.location,
                    auto_repeat: p.auto_repeat,
                    key_code: p.windows_virtual_key_code,
                    commands: p.commands,
                };
                // Chrome consumes a pending suppression only for char. A new
                // keydown or keyup clears it; insertText is independent. Do not
                // change sequence state until all command parameters validate.
                let state = self.pages.get_mut(&cmd.page).ok_or_else(|| CdpError::server("page is gone"))?;
                if kind == KeyKind::Char {
                    if std::mem::take(&mut state.suppress_next_char) {
                        self.collector.push(Queued::Frame(msg::empty_result_frame(cmd.command.id, Some(cmd.session_id))));
                        return Ok(None);
                    }
                } else {
                    state.suppress_next_char = false;
                }
                input::dispatch_key(&page, kind, &key);
                if kind == KeyKind::RawKeyDown {
                    let same_document = self
                        .thread
                        .browser
                        .focused_frame(native_id)
                        .and_then(|frame| frame.page_dom)
                        .is_some_and(|current| Rc::ptr_eq(&page, &current));
                    if let Some(state) = self.pages.get_mut(&cmd.page) {
                        state.suppress_next_char = !same_document;
                    }
                }
            }
            "dispatchMouseEvent" => {
                let p: MouseParams = cmd.command.params()?;
                let kind = match p.kind.as_str() {
                    "mousePressed" => MouseKind::Pressed,
                    "mouseReleased" => MouseKind::Released,
                    "mouseMoved" => MouseKind::Moved,
                    "mouseWheel" => MouseKind::Wheel,
                    _ => return Err(CdpError::invalid_params("Invalid mouse event type")),
                };
                let button = match p.button.as_deref().unwrap_or("none") {
                    "none" => MouseButton::None,
                    "left" => MouseButton::Left,
                    "right" => MouseButton::Right,
                    "middle" => MouseButton::Middle,
                    "back" => MouseButton::Back,
                    "forward" => MouseButton::Forward,
                    _ => return Err(CdpError::invalid_params("Invalid mouse button")),
                };
                if p.buttons > 31 || ![p.x, p.y, p.delta_x, p.delta_y].iter().all(|v| v.is_finite()) {
                    return Err(CdpError::invalid_params("Invalid mouse coordinates or button mask"));
                }
                let pressure = if p.buttons == 0 { 0.0 } else { 0.5 };
                if p.timestamp.is_some() {
                    return Err(CdpError::unsupported("Input timestamp"));
                }
                // A pen carries its pressure, tilt and twist (ranges as Chrome checks them);
                // the mouse has none of them.
                let pen = match p.pointer_type.as_deref() {
                    None | Some("mouse") => {
                        if p.force.is_some_and(|v| v != pressure)
                            || p.tangential_pressure != 0.0
                            || p.tilt_x != 0
                            || p.tilt_y != 0
                            || p.twist != 0
                        {
                            return Err(CdpError::unsupported("Input custom pressure, tilt or twist for a mouse"));
                        }
                        None
                    }
                    Some("pen") => {
                        let force = p.force.unwrap_or(0.5);
                        if !(0.0..=1.0).contains(&force)
                            || !(-1.0..=1.0).contains(&p.tangential_pressure)
                            || !(-90..=90).contains(&p.tilt_x)
                            || !(-90..=90).contains(&p.tilt_y)
                            || p.twist > 359
                        {
                            return Err(CdpError::invalid_params("Invalid pen pressure, tilt or twist"));
                        }
                        Some(input::PenState {
                            tilt_x: p.tilt_x as f64,
                            tilt_y: p.tilt_y as f64,
                            twist: p.twist as f64,
                            pressure: force,
                            tangential_pressure: p.tangential_pressure,
                        })
                    }
                    Some(_) => return Err(CdpError::invalid_params("Invalid pointer type")),
                };
                // A point over an iframe goes to its document, in its own
                // viewport coordinates (recursively); only the innermost
                // document receives the mouse events.
                let main_page = page.clone();
                let has_child_frames = self.thread.browser.has_child_frames(native_id);
                let modifiers_val = modifiers(p.modifiers)?;
                // The left/active press's chain of documents (see `press_chain`): set by the press, spent by the release.
                let press_chain = if has_child_frames {
                    self.pages.get(&cmd.page).map(|state| state.press_chain.clone()).unwrap_or_default()
                } else {
                    Vec::new()
                };
                let mut frames_buf = Vec::new();
                let (page, x, y) = if has_child_frames || !press_chain.is_empty() {
                    frames_buf = self.frame_chain(native_id, page, p.x, p.y);
                    if (p.buttons != 0 || kind == MouseKind::Released) && !press_chain.is_empty() {
                        if let Some((press_doc, _)) = press_chain.last() {
                            if !press_doc.is_disposed() {
                                let left_press_doc = frames_buf.last().is_some_and(|(d, _, _, _)| !Rc::ptr_eq(d, press_doc));
                                if press_chain.len() == 1
                                    && left_press_doc
                                    && !input::mouse_pending_capture(press_doc)
                                    && input::mouse_has_capture(press_doc)
                                {
                                    let flush_mouse = MouseInput {
                                        x: p.x,
                                        y: p.y,
                                        button,
                                        buttons: p.buttons,
                                        click_count: p.click_count,
                                        modifiers: modifiers_val,
                                        delta_x: p.delta_x,
                                        delta_y: p.delta_y,
                                        pen,
                                        ..MouseInput::default()
                                    };
                                    input::flush_mouse_capture_lost(press_doc, &flush_mouse);
                                }
                                let native_dragging = self.pages.get(&cmd.page).is_some_and(|state| state.native_drag.is_some());
                                let drag_leaving_frame = native_dragging
                                    || (kind == MouseKind::Moved && p.buttons & 1 != 0 && input::drag_pending(press_doc));
                                if !drag_leaving_frame && (input::mouse_has_capture(press_doc) || press_chain.len() > 1) {
                                    if let Some(captured_frames) = self.transform_chain(&press_chain, p.x, p.y) {
                                        frames_buf = captured_frames;
                                    }
                                }
                            }
                        }
                    }
                    let Some((page, x, y, _)) = frames_buf.last().cloned() else { return Err(CdpError::server("page is gone")) };
                    (page, x, y)
                } else {
                    (page, p.x, p.y)
                };
                let mouse = MouseInput {
                    x,
                    y,
                    button,
                    buttons: p.buttons,
                    click_count: p.click_count,
                    modifiers: modifiers_val,
                    delta_x: p.delta_x,
                    delta_y: p.delta_y,
                    pen,
                    ..MouseInput::default()
                };
                if (kind == MouseKind::Pressed && (p.button.as_deref() == Some("left") || press_chain.is_empty()))
                    || (kind == MouseKind::Released && p.buttons == 0)
                {
                    if let Some(state) = self.pages.get_mut(&cmd.page) {
                        state.press_chain = if kind == MouseKind::Pressed && has_child_frames {
                            frames_buf.iter().map(|(d, _, _, owner)| (d.clone(), *owner)).collect()
                        } else {
                            Vec::new()
                        };
                    }
                }
                // The documents around the innermost one hear the pointer too: the frames it left see it go, the
                // parents see it over the frame's element.
                // (None while the engine drives a drag: Chrome sends the page no mouse or pointer events then.)
                if kind != MouseKind::Wheel && self.pages.get(&cmd.page).is_none_or(|state| state.native_drag.is_none()) {
                    if has_child_frames {
                        self.update_frame_hover(cmd.page, &frames_buf, &mouse);
                    } else if let Some(state) = self.pages.get_mut(&cmd.page) {
                        let same_doc = state.hover_documents.len() == 1 && Rc::ptr_eq(&state.hover_documents[0], &page);
                        if !same_doc {
                            let before = std::mem::replace(&mut state.hover_documents, vec![page.clone()]);
                            for doc in before.iter().rev().filter(|d| !Rc::ptr_eq(d, &page)) {
                                input::pointer_left_document(doc, &mouse);
                            }
                        }
                    }
                }
                let intercept = self.pages.get(&cmd.page).is_some_and(|state| state.intercept_drags);
                // A drag the engine drives: the pointer stream ended at its start, moves feed the
                // target under the pointer and the release drops (Chrome's own drag loop).
                let native = self.pages.get_mut(&cmd.page).and_then(|state| state.native_drag.take());
                if let Some((source, data)) = native {
                    // The document that last had the drag over it (the source's, to begin with).
                    let was_over = self.pages.get_mut(&cmd.page).and_then(|state| state.native_drag_over.take());
                    if kind != MouseKind::Pressed && kind != MouseKind::Wheel && source.is_disposed() {
                        // The source document went away (a reload or navigation in `dragstart`): Chrome's drag
                        // belongs to the tab and goes on. The document now under the pointer gets it as a drag
                        // entering from outside, with the data the source left, and the drop lands there.
                        let result = match kind {
                            MouseKind::Moved => input::dispatch_drag(&page, DragKind::Over, mouse.x, mouse.y, &data, mouse.modifiers),
                            _ => input::dispatch_drag(&page, DragKind::Drop, mouse.x, mouse.y, &data, mouse.modifiers),
                        };
                        if kind == MouseKind::Moved && result.is_ok() {
                            if let Some(state) = self.pages.get_mut(&cmd.page) {
                                state.native_drag = Some((page.clone(), data));
                                state.native_drag_over = Some(page.clone());
                            }
                        }
                        self.collector.push(Queued::Frame(msg::empty_result_frame(cmd.command.id, Some(cmd.session_id))));
                        return Ok(None);
                    }
                    if source.is_disposed() || kind == MouseKind::Pressed {
                        let _ = input::dispatch_drag(&source, DragKind::Cancel, mouse.x, mouse.y, &data, mouse.modifiers);
                        if let Some(over) = was_over.filter(|o| !Rc::ptr_eq(o, &source) && !o.is_disposed()) {
                            input::dispatch_drag_leave(&over, mouse.x, mouse.y, &data, mouse.modifiers);
                        }
                    } else {
                        // The drag follows the pointer into other documents of the page (frames, or the
                        // page around one): the one it left hears it leave, the one it is over gets it
                        // as a drag entering from outside, and the source still ends it.
                        if let Some(over) = was_over.filter(|o| !Rc::ptr_eq(o, &page) && !Rc::ptr_eq(o, &source) && !o.is_disposed()) {
                            input::dispatch_drag_leave(&over, mouse.x, mouse.y, &data, mouse.modifiers);
                        }
                        let result = match kind {
                            MouseKind::Moved if Rc::ptr_eq(&page, &source) => {
                                input::dispatch_drag(&source, DragKind::Over, mouse.x, mouse.y, &data, mouse.modifiers)
                            }
                            MouseKind::Moved => {
                                input::dispatch_drag_across(&source, &page, DragKind::Over, mouse.x, mouse.y, &data, mouse.modifiers)
                            }
                            MouseKind::Released if Rc::ptr_eq(&page, &source) => {
                                input::dispatch_drag(&source, DragKind::Drop, mouse.x, mouse.y, &data, mouse.modifiers)
                            }
                            MouseKind::Released => {
                                input::dispatch_drag_across(&source, &page, DragKind::Drop, mouse.x, mouse.y, &data, mouse.modifiers)
                            }
                            _ => Ok(()),
                        };
                        if kind != MouseKind::Released && result.is_ok() {
                            if let Some(state) = self.pages.get_mut(&cmd.page) {
                                state.native_drag = Some((source, data));
                                state.native_drag_over = Some(page.clone());
                            }
                        } else if kind == MouseKind::Released {
                            // (A drop that failed has nothing left to end.)
                            let _ = result;
                        }
                        self.collector.push(Queued::Frame(msg::empty_result_frame(cmd.command.id, Some(cmd.session_id))));
                        return Ok(None);
                    }
                }
                // A move with the left button down may start the drag of a press that landed in another document
                // of the page (Chrome captures the mouse to the pressed frame): the drag source lives there,
                // wherever the pointer already is, and the move is not an event of the document under it.
                let mut drag_doc = page.clone();
                let mut started = None;
                if let Some((press, _)) = press_chain.last().filter(|(d, _)| !Rc::ptr_eq(d, &page)) {
                    if kind == MouseKind::Released {
                        input::clear_pending_drag(press);
                    } else if kind == MouseKind::Moved && p.buttons & 1 != 0 && input::drag_pending(press) {
                        // The pointer in the press document's viewport coordinates: down the chain's inverse transforms.
                        let mut at = Some((p.x, p.y));
                        for (i, (doc, owner)) in press_chain[..press_chain.len() - 1].iter().enumerate() {
                            let child = &press_chain[i + 1].0;
                            at = at.and_then(|(x, y)| {
                                super::dom::FrameTransform::of_owner_with_child(doc, (*owner)?, Some(child))?.inverse_point(x, y)
                            });
                        }
                        if let Some((x, y)) = at {
                            started = input::start_pending_drag(press, &MouseInput { x, y, ..mouse.clone() });
                            if started.is_some() {
                                drag_doc = press.clone();
                            }
                        }
                    }
                }
                // Without interception a drag that starts is still started, and driven here.
                let dragged = match started {
                    Some(data) => Some(data),
                    None if kind == MouseKind::Wheel && frames_buf.len() > 1 => {
                        let (mut rem_x, mut rem_y) =
                            input::dispatch_wheel_with_remainder(&page, &mouse).map_err(CdpError::server)?;
                        if rem_x != 0.0 || rem_y != 0.0 {
                            for (parent_doc, _, _, owner) in frames_buf[..frames_buf.len() - 1].iter().rev() {
                                if parent_doc.is_disposed() {
                                    break;
                                }
                                let Some(owner_el) = *owner else { break };
                                (rem_x, rem_y) = input::chain_wheel_from_element(parent_doc, owner_el, rem_x, rem_y);
                                if rem_x == 0.0 && rem_y == 0.0 {
                                    break;
                                }
                            }
                        }
                        None
                    }
                    None => input::dispatch_mouse_intercepting_drags(&page, kind, &mouse, true).map_err(CdpError::server)?,
                };
                let moved_frame_gone = kind == MouseKind::Moved
                    && (page.is_disposed()
                        || (!Rc::ptr_eq(&page, &main_page)
                            && self.with_frame_of_document(cmd.page, &page, |_| ()).is_none()));
                if moved_frame_gone {
                    let recovery = self.frame_chain(native_id, main_page, p.x, p.y);
                    if let Some((r_page, rx, ry, _)) = recovery.last().cloned() {
                        if !Rc::ptr_eq(&r_page, &page) {
                            let r_mouse = MouseInput { x: rx, y: ry, ..mouse.clone() };
                            self.update_frame_hover(cmd.page, &recovery, &r_mouse);
                            let _ = input::dispatch_mouse_skip_raw(&r_page, &r_mouse);
                        }
                    }
                }
                if let Some(data) = dragged {
                    if intercept {
                        self.event("Input.dragIntercepted", &drag_data_json(&data), cmd.session_id);
                    } else {
                        // The drag is over the document under the pointer, which may not be its source's.
                        let _ = if Rc::ptr_eq(&drag_doc, &page) {
                            input::dispatch_drag(&page, DragKind::Enter, mouse.x, mouse.y, &data, mouse.modifiers)
                        } else {
                            input::dispatch_drag_across(&drag_doc, &page, DragKind::Enter, mouse.x, mouse.y, &data, mouse.modifiers)
                        };
                        if let Some(state) = self.pages.get_mut(&cmd.page) {
                            state.native_drag = Some((drag_doc, data));
                            state.native_drag_over = Some(page.clone());
                        }
                    }
                }
            }
            "dispatchTouchEvent" => self.dispatch_touch(cmd, native_id, page)?,
            "dispatchDragEvent" => {
                let p: DragParams = cmd.command.params()?;
                let kind = match p.kind.as_str() {
                    "dragEnter" => DragKind::Enter,
                    "dragOver" => DragKind::Over,
                    "drop" => DragKind::Drop,
                    "dragCancel" => DragKind::Cancel,
                    _ => return Err(CdpError::invalid_params("Invalid drag event type")),
                };
                if !p.x.is_finite() || !p.y.is_finite() {
                    return Err(CdpError::invalid_params("Invalid drag coordinates"));
                }
                if !p.data.files.is_empty() {
                    return Err(CdpError::unsupported("Input drag events carrying files"));
                }
                if pyro_webapi::layout_api::hit_test(&page, p.x, p.y)
                    .is_some_and(|node| self.thread.browser.frame_of_owner(native_id, node).is_some())
                {
                    return Err(CdpError::unsupported("Input drag targeting a child frame"));
                }
                let data = DragData {
                    items: p
                        .data
                        .items
                        .into_iter()
                        .map(|i| DragItem {
                            mime_type: i.mime_type,
                            data: i.data,
                            title: i.title,
                            base_url: i.base_url,
                        })
                        .collect(),
                    drag_operations_mask: p.data.drag_operations_mask,
                    from_source: false,
                };
                input::dispatch_drag(&page, kind, p.x, p.y, &data, modifiers(p.modifiers)?)
                    .map_err(CdpError::server)?;
            }
            _ => return Err(CdpError::unsupported(&cmd.command.method)),
        }
        // The event's script ran in this command, not in a loop task: tell the hooks (Long Tasks,
        // Long Animation Frames) it was a task.
        self.thread.browser.direct_task_finished(started, std::time::Instant::now());
        self.collector.push(Queued::Frame(msg::empty_result_frame(cmd.command.id, Some(cmd.session_id))));
        Ok(None)
    }
}

impl EngineHost {
    /// Input.dispatchTouchEvent, validated as Chrome does (same messages)
    /// before anything is dispatched. The first touch of a sequence picks
    /// the (innermost frame) document under it; every touch of the sequence
    /// goes to that document.
    fn dispatch_touch(
        &mut self,
        cmd: &PageCommand<'_, '_>,
        native_id: pyro_browser::PageId,
        main: Rc<pyro_webapi::PageDom>,
    ) -> CdpResult<()> {
        let p: TouchParams = cmd.command.params()?;
        let kind = match p.kind.as_str() {
            "touchStart" => TouchKind::Start,
            "touchMove" => TouchKind::Move,
            "touchEnd" => TouchKind::End,
            "touchCancel" => TouchKind::Cancel,
            other => return Err(CdpError::invalid_params(format!("Unexpected event type '{other}'"))),
        };
        if matches!(kind, TouchKind::Start | TouchKind::Move) && p.touch_points.is_empty() {
            return Err(CdpError::invalid_params("TouchStart and TouchMove must have at least one touch point."));
        }
        if kind == TouchKind::Cancel && !p.touch_points.is_empty() {
            return Err(CdpError::invalid_params("TouchCancel must not have any touch points."));
        }
        let state = self.pages.get(&cmd.page).ok_or_else(|| CdpError::server("page is gone"))?;
        let active = state.touches.is_active()
            && state.touch_document.as_ref().is_some_and(|(d, _)| !d.is_disposed() || d.is_nested_frame());
        if kind != TouchKind::Start && !active {
            return Err(CdpError::invalid_params("Must send a TouchStart first to start a new touch."));
        }
        for t in &p.touch_points {
            if let Some(id) = t.id.filter(|id| *id < 0.0 || *id >= (i32::MAX - 1) as f64) {
                return Err(CdpError::invalid_params(format!("TouchPoint id '{}' is out of valid range.", id as i64)));
            }
            let outside = |v: Option<f64>, lo: f64, hi: f64| v.is_some_and(|v| !(lo..=hi).contains(&v));
            if outside(t.force, 0.0, 1.0) {
                return Err(CdpError::invalid_params("'force' should be in the range of [0,1]"));
            }
            if outside(t.tangential_pressure, -1.0, 1.0) {
                return Err(CdpError::invalid_params("'tangentialPressure' should be in the range of [-1,1]"));
            }
            if outside(t.tilt_x, -90.0, 90.0) {
                return Err(CdpError::invalid_params("'tiltX' should be in the range of [-90,90]"));
            }
            if outside(t.tilt_y, -90.0, 90.0) {
                return Err(CdpError::invalid_params("'tiltY' should be in the range of [-90,90]"));
            }
            if outside(t.twist, 0.0, 359.0) {
                return Err(CdpError::invalid_params("'twist' should be in the range of [0,359]"));
            }
        }
        let with_id = p.touch_points.iter().filter(|t| t.id.is_some()).count();
        if with_id != 0 && with_id != p.touch_points.len() {
            return Err(CdpError::invalid_params("All or none of the provided TouchPoints must supply ids."));
        }
        let numbers = |t: &TouchPointParams| {
            [Some(t.x), Some(t.y), t.radius_x, t.radius_y, t.rotation_angle, t.force, t.id]
                .into_iter()
                .flatten()
                .all(f64::is_finite)
        };
        if !p.touch_points.iter().all(numbers) {
            return Err(CdpError::invalid_params("Invalid touch point coordinates"));
        }
        let mut points: Vec<TouchInput> = p
            .touch_points
            .iter()
            .enumerate()
            .map(|(i, t)| TouchInput {
                id: t.id.map_or(i as i64, |id| id as i64),
                x: t.x,
                y: t.y,
                radius_x: t.radius_x.unwrap_or(1.0),
                radius_y: t.radius_y.unwrap_or(1.0),
                rotation_angle: t.rotation_angle.unwrap_or(0.0),
                force: t.force.unwrap_or(1.0),
            })
            .collect();
        let state = self.pages.get_mut(&cmd.page).ok_or_else(|| CdpError::server("page is gone"))?;
        if kind == TouchKind::End && points.iter().any(|t| !state.touches.has(t.id)) {
            return Err(CdpError::invalid_params("Must send a TouchStart first to start a new touch."));
        }
        let mut ids: Vec<i64> = if active { state.touches.ids() } else { Vec::new() };
        if matches!(kind, TouchKind::Start | TouchKind::Move) {
            ids.extend(points.iter().map(|t| t.id));
            ids.sort_unstable();
            ids.dedup();
            if ids.len() > 16 {
                return Err(CdpError::server("Exceeded maximum touch points limit of 16"));
            }
        }
        let mods = Modifiers::from_cdp(p.modifiers & 15);
        let raw_points = points.clone();
        let state = self.pages.get_mut(&cmd.page).ok_or_else(|| CdpError::server("page is gone"))?;
        let mut touches = std::mem::take(&mut state.touches);
        let existing = state.touch_document.clone().filter(|_| active);
        let mut transitioned = false;
        let (document, transforms) = match existing {
            Some((old_doc, old_transforms)) => {
                if !old_doc.is_disposed() && matches!(kind, TouchKind::Move | TouchKind::End) {
                    let mut old_points = raw_points.clone();
                    for t in &mut old_points {
                        for transform in old_transforms.iter().rev() {
                            (t.x, t.y) = transform
                                .inverse_point(t.x, t.y)
                                .ok_or_else(|| CdpError::server("Touch frame transform is not invertible"))?;
                        }
                    }
                    input::flush_touch_capture_lost(&old_doc, &mut touches, &old_points, mods);
                }
                let keep_doc = !old_doc.is_disposed()
                    && (!matches!(kind, TouchKind::Move | TouchKind::End)
                        || raw_points.is_empty()
                        || input::touch_sequence_has_capture(&old_doc, &touches));
                if keep_doc {
                    (old_doc, old_transforms)
                } else {
                    let first = &raw_points[0];
                    let frames = self.frame_chain(native_id, main.clone(), first.x, first.y);
                    let new_doc = frames
                        .last()
                        .map(|(d, _, _, _)| d.clone())
                        .unwrap_or_else(|| main.clone());
                    if !old_doc.is_disposed() && Rc::ptr_eq(&new_doc, &old_doc) {
                        (old_doc, old_transforms)
                    } else {
                        let frame = self
                            .with_frame_of_document(cmd.page, &new_doc, |f| (f.parent.clone(), f.owner))
                            .ok_or_else(|| CdpError::server("Touch frame is gone"))?;
                        let new_transforms = self.frame_transforms(cmd.page, &frame)?;
                        let mut new_points = raw_points.clone();
                        for t in &mut new_points {
                            for transform in new_transforms.iter().rev() {
                                (t.x, t.y) = transform
                                    .inverse_point(t.x, t.y)
                                    .ok_or_else(|| CdpError::server("Touch frame transform is not invertible"))?;
                            }
                        }
                        let old_live = !old_doc.is_disposed()
                            && (!old_doc.is_nested_frame()
                                || self.with_frame_of_document(cmd.page, &old_doc, |_| ()).is_some());
                        let owner_in_old = if !old_live {
                            None
                        } else {
                            frames.iter().find(|(d, _, _, _)| Rc::ptr_eq(d, &old_doc)).and_then(|(_, _, _, o)| *o)
                        };
                        let owner_in_new = if !old_live {
                            None
                        } else {
                            self.ancestor_owner_of_doc(cmd.page, &old_doc, &new_doc)
                        };
                        input::cross_frame_touch_transition(
                            old_live.then_some(&old_doc),
                            &new_doc,
                            &mut touches,
                            &new_points,
                            owner_in_old,
                            owner_in_new,
                            kind == TouchKind::Move,
                            mods,
                        );
                        transitioned = true;
                        (new_doc, new_transforms)
                    }
                }
            }
            None => {
                // Touches left down in a document since navigated away from.
                touches.clear();
                let first = &points[0];
                let (document, _, _) = self.descend_into_frames(native_id, main, first.x, first.y);
                let frame = self
                    .with_frame_of_document(cmd.page, &document, |f| (f.parent.clone(), f.owner))
                    .ok_or_else(|| CdpError::server("Touch frame is gone"))?;
                let transforms = self.frame_transforms(cmd.page, &frame)?;
                (document, transforms)
            }
        };
        for t in &mut points {
            for transform in transforms.iter().rev() {
                (t.x, t.y) = transform
                    .inverse_point(t.x, t.y)
                    .ok_or_else(|| CdpError::server("Touch frame transform is not invertible"))?;
            }
        }
        let result = if transitioned && kind == TouchKind::Move {
            Ok(())
        } else {
            input::dispatch_touch(&document, &mut touches, kind, &points, mods)
        };
        if let Some(state) = self.pages.get_mut(&cmd.page) {
            state.touch_document = touches.is_active().then_some((document, transforms));
            state.touches = touches;
        }
        result.map_err(CdpError::server)
    }

    fn transform_chain(
        &self,
        chain: &[(Rc<pyro_webapi::PageDom>, Option<pyro_dom::NodeId>)],
        mut x: f64,
        mut y: f64,
    ) -> Option<Vec<(Rc<pyro_webapi::PageDom>, f64, f64, Option<pyro_dom::NodeId>)>> {
        let mut out = Vec::with_capacity(chain.len());
        for (i, (doc, owner)) in chain.iter().enumerate() {
            if doc.is_disposed() {
                return None;
            }
            out.push((doc.clone(), x, y, *owner));
            if i + 1 < chain.len() {
                let owner_id = (*owner)?;
                let child = &chain[i + 1].0;
                (x, y) = super::dom::FrameTransform::of_owner_with_child(doc, owner_id, Some(child))?.inverse_point(x, y)?;
            }
        }
        Some(out)
    }

    fn ancestor_owner_of_doc(
        &self,
        page: crate::target::PageKey,
        child_doc: &Rc<pyro_webapi::PageDom>,
        target_parent: &Rc<pyro_webapi::PageDom>,
    ) -> Option<pyro_dom::NodeId> {
        let page_id = self.pages.get(&page)?.id;
        let (mut parent_id, mut owner) = self.with_frame_of_document(page, child_doc, |f| (f.parent.clone(), f.owner))?;
        while let (Some(pid), Some(own)) = (parent_id, owner) {
            let (next_parent, next_owner, dom) =
                self.thread.browser.with_frame(page_id, &pid, |f| (f.parent.clone(), f.owner, f.page_dom.clone()))?;
            if dom.is_some_and(|d| Rc::ptr_eq(&d, target_parent)) {
                return Some(own);
            }
            parent_id = next_parent;
            owner = next_owner;
        }
        None
    }

    /// The documents of the frames under (x, y), outermost (the page's) first, each with the point in its own viewport
    /// coordinates and, for all but the innermost, the element of it that owns the next frame.
    fn frame_chain(
        &self,
        page_id: pyro_browser::PageId,
        mut page: Rc<pyro_webapi::PageDom>,
        mut x: f64,
        mut y: f64,
    ) -> Vec<(Rc<pyro_webapi::PageDom>, f64, f64, Option<pyro_dom::NodeId>)> {
        let mut chain = Vec::new();
        for _ in 0..32 {
            let next = if self.thread.browser.has_child_frames(page_id) {
                (|| {
                    let node = pyro_webapi::layout_api::hit_test(&page, x, y)?;
                    let frame_id = self.thread.browser.frame_of_owner(page_id, node)?;
                    let child = self.thread.browser.with_frame(page_id, &frame_id, |f| f.page_dom.clone()).flatten()?;
                    // The child viewport starts at the iframe's content box (or the fitted SVG rect).
                    let transform = super::dom::FrameTransform::of_owner_with_child(&page, node, Some(&child))?;
                    let local = transform.inverse_point(x, y)?;
                    if transform.outside_clip(local.0, local.1) {
                        return None;
                    }
                    Some((node, child, local))
                })()
            } else {
                None
            };
            match next {
                Some((owner, child, (lx, ly))) => {
                    chain.push((page.clone(), x, y, Some(owner)));
                    (page, x, y) = (child, lx, ly);
                }
                None => {
                    chain.push((page, x, y, None));
                    break;
                }
            }
        }
        chain
    }

    /// Mouse hover across frames: a document the pointer was over and no longer is hears it leave, deepest first
    /// (`pointerout`/`pointerleave`), then each document above the innermost has its frame's owner element hovered.
    fn update_frame_hover(
        &mut self,
        key: crate::target::PageKey,
        chain: &[(Rc<pyro_webapi::PageDom>, f64, f64, Option<pyro_dom::NodeId>)],
        mouse: &MouseInput,
    ) {
        let now: Vec<Rc<pyro_webapi::PageDom>> = chain.iter().map(|c| c.0.clone()).collect();
        let Some(state) = self.pages.get_mut(&key) else { return };
        let before = std::mem::replace(&mut state.hover_documents, now.clone());
        for doc in before.iter().rev().filter(|d| !now.iter().any(|n| Rc::ptr_eq(n, d))) {
            input::pointer_left_document(doc, mouse);
        }
        for (doc, x, y, owner) in chain {
            if let Some(owner) = owner {
                input::pointer_over_frame_owner(doc, *owner, &MouseInput { x: *x, y: *y, ..mouse.clone() });
            }
        }
    }

    /// The innermost frame document under (x, y) and the point in its
    /// viewport coordinates.
    fn descend_into_frames(
        &self,
        page_id: pyro_browser::PageId,
        mut page: Rc<pyro_webapi::PageDom>,
        mut x: f64,
        mut y: f64,
    ) -> (Rc<pyro_webapi::PageDom>, f64, f64) {
        // No frame to descend into: the dispatch does the page's one hit test.
        if !self.thread.browser.has_child_frames(page_id) {
            return (page, x, y);
        }
        for _ in 0..32 {
            let Some(node) = pyro_webapi::layout_api::hit_test(&page, x, y) else { break };
            let Some(frame_id) = self.thread.browser.frame_of_owner(page_id, node) else { break };
            let Some(child) = self.thread.browser.with_frame(page_id, &frame_id, |f| f.page_dom.clone()).flatten()
            else {
                break;
            };
            // The child viewport starts at the iframe's content box (or the fitted SVG rect).
            let Some(transform) = super::dom::FrameTransform::of_owner_with_child(&page, node, Some(&child)) else { break };
            let Some(local) = transform.inverse_point(x, y) else { break };
            if transform.outside_clip(local.0, local.1) {
                break;
            }
            (x, y) = local;
            page = child;
        }
        (page, x, y)
    }
}
