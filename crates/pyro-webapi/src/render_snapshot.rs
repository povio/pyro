//! What a renderer needs to paint the document as it is now
//! ([`PageDom::render_snapshot`]): HTML with form state written in, live
//! sheet text, the emulated viewport and the window scroll position. Plain
//! data, so another thread can render it.
//!
//! Canvas bitmaps and `<video>` frames travel beside the document
//! ([`RenderSnapshot::canvases`]).
//! Not captured: video pixels, iframe contents (empty boxes),
//! `:active` state (the hovered
//! and focused elements are carried as render keys for the renderer to
//! apply, and so is the selection), the caret, CSS animations/transitions (rendered at
//! their final values), shadow-tree style scoping (shadow `<style>` applies
//! document-wide).

use std::collections::HashMap;

use pyro_dom::snapshot::RenderHtml;
use pyro_dom::NodeId;

use crate::PageDom;

#[derive(Clone, Debug, Default)]
pub struct RenderSnapshot {
    /// Empty when `tree` is set.
    pub html: String,
    /// The document as keyed nodes ([`PageDom::render_snapshot_tree`]).
    pub tree: Option<pyro_dom::snapshot::RenderTree>,
    /// `<link rel=stylesheet>` texts by absolute URL (CSSOM edits included).
    pub sheets: HashMap<String, String>,
    /// CSS px.
    pub width: u32,
    pub height: u32,
    pub device_scale_factor: f64,
    pub dark: bool,
    /// Emulated `print` media.
    pub print: bool,
    pub scroll_x: f64,
    pub scroll_y: f64,
    /// Scrolled elements by render key, with their offset (CSS px), in
    /// every form.
    pub element_scroll: Vec<(u64, (f64, f64))>,
    /// The `position: sticky` elements that their scroll containers hold
    /// away from their laid-out place, by render key, with that offset (CSS
    /// px), in every form.
    pub sticky_offsets: Vec<(u64, (f64, f64))>,
    /// The current scroll targets (CSS Overflow 5 § 2.1) by render key, each scroll container's
    /// (`u64::MAX`: the viewport's) with its target's, in every form.
    pub scroll_targets: Vec<(u64, u64)>,
    pub popover_anchors: Vec<(u64, u64)>,
    pub canvas_drawn_transforms: Vec<(u64, u64, [f64; 6])>,
    /// Render keys (`pyro_dom::snapshot::render_key`) of the element under the
    /// pointer and the focused element, in every form.
    pub hovered: Option<u64>,
    pub focused: Option<u64>,
    pub active: Option<u64>,
    pub focus_visible: bool,
    pub vertical_scroll_disabled: bool,
    pub navigation_urls: (Option<String>, Option<String>, Option<String>),
    /// Bitmaps of the canvases drawn on (`PageDom::canvas_bitmaps_for_render`), in
    /// every form, with whether the RGBA rows are premultiplied.
    pub canvases: Vec<(NodeId, u32, u32, std::sync::Arc<Vec<u8>>, bool)>,
    /// The elements among `canvases` whose pixels a page must not read back (a video frame of
    /// media of another origin without CORS: `current_frame`'s `clean` is false), which the
    /// renderer marks so that the HTML-in-Canvas privacy paint taints the canvas.
    pub tainting_canvases: Vec<NodeId>,
    /// An XML document (`pyro_dom::Dom::is_xml_document`), in every form.
    pub xml_document: bool,
    /// Visual Hebrew encoding `ISO-8859-8` (`pyro_dom::Dom::is_iso_8859_8`).
    pub iso_8859_8: bool,
    /// Document character encoding label (`pyro_dom::Dom::charset`).
    pub charset: Option<String>,
    /// A document in quirks mode (`pyro_dom::Dom::is_quirks_mode`), in every form.
    pub quirks_mode: bool,
    /// A document in limited-quirks mode (`pyro_dom::Dom::is_limited_quirks_mode`), in every form.
    pub limited_quirks_mode: bool,
    /// The document's HTTP `Content-Language`
    /// (`pyro_dom::Dom::content_language`), in every form.
    pub content_language: Option<String>,
    /// pyro: the nonce the markup was serialised with (its engine attributes' names carry it:
    /// `pyro_dom::snapshot::engine_name`): a renderer of the markup alone (a `capture_only`
    /// snapshot) needs it to take them, and takes none otherwise.
    pub nonce: String,
    /// The document's `CSS.registerProperty()` registrations, in order, in every form: name,
    /// syntax, inherits, initial value.
    pub registered_properties: Vec<(String, String, bool, Option<String>)>,
    /// The document selection as a renderer paints it, in every form: from
    /// the start to the end, each a text node's render key and an offset in
    /// UTF-16 code units of its data (`text_selection`).
    pub selection: Option<((u64, u32), (u64, u32))>,
    /// The highlights under the selection, bottom first, in every form: custom highlights
    /// (`CSS.highlights`, by priority, then registration) by name, then the target text (`None`),
    /// each with its ranges as [`RenderSnapshot::selection`]'s.
    pub highlights: Vec<(Option<String>, Vec<((u64, u32), (u64, u32))>)>,
    /// The focused text control's selection, in every form: its render key and the selection's
    /// start and end in UTF-16 code units of its value.
    pub control_selection: Option<(u64, u32, u32)>,
    /// The replaced elements (images, video, canvas) the document selection holds, in every
    /// form: their render keys (painted with the selection's tint).
    pub selected_replaced: Vec<u64>,
    /// Custom highlights covering replaced elements (images, video, canvas), bottom first.
    pub highlighted_replaced: Vec<(Option<String>, Vec<u64>)>,
    /// Highlights addressed by 0-based preorder text-node index (for child frame HTML snapshots).
    pub frame_highlights: Vec<(Option<String>, Vec<((usize, u32), (usize, u32))>)>,
    /// The caret in editable content, in every form: the render key of a text node and
    /// an offset in UTF-16 code units of its data, or of an element with no text at the caret
    /// and 0 (`caret_point`).
    pub caret: Option<(u64, u32)>,
    /// The element `:target` matches (its render key), in every form.
    pub url_target: Option<u64>,
}

/// How a snapshot carries the document.
#[derive(Clone, Copy)]
enum Form {
    Html,
    Tree,
    None,
}

impl PageDom {
    /// Snapshot of the document for rendering. `base_url` resolves link
    /// URLs (the frame's base URL); `mark` puts a valueless attribute on one
    /// element (a screenshot clip target).
    pub fn render_snapshot(&self, base_url: &str, mark: Option<(NodeId, &str)>) -> RenderSnapshot {
        self.snapshot_as(base_url, mark, Form::Html, &[])
    }

    /// pyro: a frame's [`PageDom::render_snapshot`] with its animations now: its animated
    /// elements carry their render keys (`data-pyro-key`) for the renderer to sample them into
    /// the frame's document.
    pub fn render_snapshot_frame(
        self: &std::rc::Rc<Self>,
        base_url: &str,
        transitions: &[pyro_dom::geometry::TransitionFrame],
    ) -> (RenderSnapshot, Option<pyro_dom::animation::AnimationFrame>, Vec<(u64, String)>) {
        let frame = self.animation_frame();
        let cues: Vec<(u64, String)> = self
            .video_cues()
            .into_iter()
            .map(|(node, json)| (pyro_dom::snapshot::render_key(node), json))
            .collect();
        let layout_keys = if self.layout_worklet.borrow().is_some() {
            let layout = self.layout();
            let dom = self.dom.borrow();
            layout.layout_worklet_keys(&dom)
        } else {
            Vec::new()
        };
        if frame.elements.is_empty() && transitions.is_empty() && cues.is_empty() && layout_keys.is_empty() {
            return (self.snapshot_as(base_url, None, Form::Html, &[]), None, cues);
        }
        let mut keys: Vec<u64> = frame.elements.iter().map(|e| e.key).collect();
        for scope in transitions {
            keys.push(scope.root);
            keys.extend(scope.new.iter().map(|item| item.key));
        }
        keys.extend(cues.iter().map(|&(k, _)| k));
        keys.extend(layout_keys);
        (
            self.snapshot_as(base_url, None, Form::Html, &keys),
            (!frame.elements.is_empty()).then_some(frame),
            cues,
        )
    }

    /// Clears any presented snapshot retained across HTML-in-Canvas `onpaint`.
    pub fn clear_pre_paint_snapshot(&self) {
        *self.pre_paint_render.borrow_mut() = None;
    }

    /// Captures the pre-`onpaint` presented render tree before [`crate::html_in_canvas::run_paint_step`]
    /// dispatches `paint` events.
    pub fn capture_pre_paint_snapshot(&self, frame_base_url: &str) {
        let base = self.render_base_url(frame_base_url);
        let pre_stamp = self.render_stamp();
        let snap = self.render_snapshot_tree(&base, None);
        *self.pre_paint_render.borrow_mut() = Some((snap, pre_stamp, base));
    }

    /// Updates canvas pixel buffers and records the post-`onpaint` render stamp on the captured
    /// pre-`onpaint` snapshot when `onpaint` actually invalidated the document or styles.
    pub fn finish_pre_paint_snapshot(&self) {
        let post_stamp = self.render_stamp();
        let changed = self
            .pre_paint_render
            .borrow()
            .as_ref()
            .is_some_and(|(_, pre_stamp, _)| *pre_stamp != post_stamp);
        if !changed {
            *self.pre_paint_render.borrow_mut() = None;
            return;
        }
        let (canvases, tainting_canvases) = self.snapshot_canvases();
        let canvas_drawn_transforms = crate::html_in_canvas::drawn_transform_keys(self);
        if let Some((snap, recorded_stamp, _)) = self.pre_paint_render.borrow_mut().as_mut() {
            snap.canvases = canvases;
            snap.tainting_canvases = tainting_canvases;
            snap.canvas_drawn_transforms = canvas_drawn_transforms;
            *recorded_stamp = post_stamp;
        }
    }

    /// Returns the pre-`onpaint` presented snapshot if no post-`onpaint` DOM/sheet changes occurred.
    pub fn pre_paint_snapshot(&self, stamp: &(u64, u64, u64), base_url: &str) -> Option<RenderSnapshot> {
        if self.view_transition_suppressed() {
            if let Some(snap) = self.suppressed_render.borrow().as_ref() {
                return Some(snap.clone());
            }
        }
        let borrowed = self.pre_paint_render.borrow();
        let (snap, recorded_stamp, base) = borrowed.as_ref()?;
        if recorded_stamp == stamp && base == base_url {
            Some(snap.clone())
        } else {
            None
        }
    }

    fn snapshot_canvases(&self) -> (Vec<(NodeId, u32, u32, std::sync::Arc<Vec<u8>>, bool)>, Vec<NodeId>) {
        let mut canvases = self.canvas_bitmaps_for_render();
        let mut tainting_canvases = self.tainted_canvases();
        for (bitmap, clean) in self.video_frames() {
            if !clean {
                tainting_canvases.push(bitmap.0);
            }
            canvases.push((bitmap.0, bitmap.1, bitmap.2, bitmap.3, false));
        }
        (canvases, tainting_canvases)
    }

    /// As [`PageDom::render_snapshot`], with the document as a keyed node
    /// list (`pyro_dom::Dom::render_tree`) instead of HTML: a renderer can
    /// diff it against the previous one. `mark`'s element is its `mark`.
    pub fn render_snapshot_tree(&self, base_url: &str, mark: Option<NodeId>) -> RenderSnapshot {
        self.snapshot_as(base_url, mark.map(|m| (m, "")), Form::Tree, &[])
    }

    /// The base URL a render snapshot's document resolves URLs against: `frame_base_url` (the
    /// frame's), or the one a `<base href>` gives the document (HTML "document base URL"; WPT
    /// css-style-attr `style-attr-urls-002`: `url()` in a style attribute under `<base>`).
    pub fn render_base_url(&self, frame_base_url: &str) -> String {
        let dom = self.dom.borrow();
        let doc = self.document();
        match (dom.document_base_url(doc), dom.document_fallback_base_url(doc)) {
            (Ok(base), Ok(fallback)) if base != fallback => base.to_owned(),
            _ => frame_base_url.to_owned(),
        }
    }

    /// Whether this document's visual state is already fully represented by the browser
    /// thread's live Blitz document (`pyro_layout::paint_page`), so screenshots/screencasts
    /// can paint directly on the browser thread without serializing a `Snapshot` or
    /// maintaining a second `BaseDocument` on `RenderWorker`.
    pub fn can_paint_live(&self) -> bool {
        self.flush_dirty_cssom_sheets();
        if !self.highlights.borrow().is_empty()
            || !self.target_text.borrow().is_empty()
            || !self.canvas_bitmaps_for_render().is_empty()
            || !self.video_frames().is_empty()
            || !self.image_anim_times().is_empty()
            || self.pre_paint_render.borrow().is_some()
            || self.view_transition_suppressed()
            || self.has_layout_worklet()
            || crate::editing::composed_selection_range(self).is_some()
        {
            return false;
        }
        let dom = self.dom.borrow();
        let doc = self.document();
        // (A hovered element does not keep a page from painting live: `Layout::sync_interaction`
        // puts `:hover` on the live document at every sync, which is all the snapshot's hover
        // carries; the renderer poisons a pending dirty tile when it changes. Proved by pixels in
        // `screencast_rgba_hovered_page_style_edits_are_dirty_tiles`. Focus and `:active` stay
        // here: their rings and states are not proved the same.)
        if dom.focused(doc).ok().flatten().is_some()
            || dom.activated(doc).is_some()
            || dom.is_xml_document(doc)
            || !dom.frame_table(doc).entries.is_empty()
            || !dom.frame_animations.is_empty()
            || !dom.frame_video_cues.is_empty()
        {
            return false;
        }
        let layout = self.layout.borrow();
        if !layout.scrolled_elements().is_empty()
            || !layout.sticky_offsets(&dom).is_empty()
            || !layout.scroll_targets(&dom).is_empty()
            || !layout.content_visibility_state(&dom).is_empty()
        {
            return false;
        }
        true
    }

    /// The viewport and scroll of a render snapshot, without the document.
    pub fn render_view(&self) -> RenderSnapshot {
        self.snapshot_as("", None, Form::None, &[])
    }

    /// Changes whenever a render snapshot of the document could: the DOM
    /// (tree, attributes, text, form state, image sizes) or the style
    /// engine's sheets. Viewport and scroll are not included.
    pub fn render_stamp(&self) -> (u64, u64, u64) {
        self.flush_dirty_cssom_sheets();
        let dom = self.dom.borrow();
        let (version, generation, _, _) = self.layout.borrow().style().observation_stamp(&dom);
        (dom.uid(), version, generation)
    }

    fn snapshot_as(&self, base_url: &str, mark: Option<(NodeId, &str)>, form: Form, keyed: &[u64]) -> RenderSnapshot {
        self.flush_dirty_cssom_sheets();
        // pyro: a mandatory snap container starts at a snap position (CSS Scroll Snap 1 § 6.3),
        // which a capture shows even when no rendering update ran since the page loaded.
        if let (Ok(dom), Ok(mut layout)) = (self.dom.try_borrow(), self.layout.try_borrow_mut()) {
            layout.snap_initial_positions(&dom);
        }
        let (canvases, tainting_canvases) = self.snapshot_canvases();
        let selection = crate::editing::composed_selection_range(self);
        let dom = self.dom.borrow();
        let selected_replaced = selection.map_or_else(Vec::new, |range| replaced_in(&dom, self.document(), range));
        let caret = if self.caret_hidden.get() {
            None
        } else {
            selection.and_then(|range| caret_point(&dom, self.document(), range))
        };
        let selection = selection.and_then(|range| text_selection(&dom, self.document(), range));
        let mut highlights = Vec::new();
        let mut highlighted_replaced = Vec::new();
        let mut frame_highlights = Vec::new();
        let text_index_map: HashMap<u64, usize> = if matches!(form, Form::Html) {
            dom.descendants(self.document())
                .ok()
                .into_iter()
                .flatten()
                .filter(|&n| crate::editing::is_text(&dom, n))
                .enumerate()
                .map(|(idx, n)| (pyro_dom::snapshot::render_key(n), idx))
                .collect()
        } else {
            HashMap::new()
        };
        {
            let custom = self.highlights.borrow();
            let mut order: Vec<&crate::highlights::CustomHighlight> = custom.iter().collect();
            order.sort_by_key(|highlight| highlight.priority);
            for highlight in order {
                let mut ranges = Vec::new();
                let mut replaced = Vec::new();
                for range in &highlight.ranges {
                    let pts = range.points();
                    if !is_valid_highlight_range(&dom, self.document(), pts, matches!(range, crate::highlights::HighlightRange::Static(..))) {
                        continue;
                    }
                    if let Some(sel) = text_selection(&dom, self.document(), pts) {
                        ranges.push(sel);
                    }
                    for key in replaced_in(&dom, self.document(), pts) {
                        if !replaced.contains(&key) {
                            replaced.push(key);
                        }
                    }
                }
                if !ranges.is_empty() {
                    if !text_index_map.is_empty() {
                        let indexed: Vec<_> = ranges
                            .iter()
                            .filter_map(|&((sk, so), (ek, eo))| {
                                Some(((*text_index_map.get(&sk)?, so), (*text_index_map.get(&ek)?, eo)))
                            })
                            .collect();
                        if !indexed.is_empty() {
                            frame_highlights.push((Some(highlight.name.clone()), indexed));
                        }
                    }
                    highlights.push((Some(highlight.name.clone()), ranges));
                }
                if !replaced.is_empty() {
                    highlighted_replaced.push((Some(highlight.name.clone()), replaced));
                }
            }
            let target: Vec<_> = self
                .target_text
                .borrow()
                .iter()
                .filter_map(|owner| text_selection(&dom, self.document(), (owner.live.start(), owner.live.end())))
                .collect();
            if !target.is_empty() {
                if !text_index_map.is_empty() {
                    let indexed: Vec<_> = target
                        .iter()
                        .filter_map(|&((sk, so), (ek, eo))| {
                            Some(((*text_index_map.get(&sk)?, so), (*text_index_map.get(&ek)?, eo)))
                        })
                        .collect();
                    if !indexed.is_empty() {
                        frame_highlights.push((None, indexed));
                    }
                }
                highlights.push((None, target));
            }
        }
        // The focused text control's selection (painted with its `::selection` style).
        let control_selection = dom.focused(self.document()).ok().flatten().and_then(|id| {
            let (start, end) = dom.selection(id).ok()?;
            Some((pyro_dom::snapshot::render_key(id), start, end))
        });
        let layout = self.layout();
        RenderSnapshot {
            canvases,
            tainting_canvases,
            selection,
            highlights,
            control_selection,
            selected_replaced,
            highlighted_replaced,
            frame_highlights,
            caret,
            url_target: dom.url_target_element(self.document()).map(pyro_dom::snapshot::render_key),
            canvas_drawn_transforms: crate::html_in_canvas::drawn_transform_keys(self),
            ..snapshot_of(&dom, &layout, self.document(), base_url, mark, form, keyed)
        }
    }

    /// Document selection and custom highlights as render-key text ranges, for
    /// HTML-in-Canvas `drawElementImage`.
    pub(crate) fn selection_and_highlights(
        &self,
    ) -> (Option<((u64, u32), (u64, u32))>, Vec<(Option<String>, Vec<((u64, u32), (u64, u32))>)>) {
        let raw_sel = crate::editing::composed_selection_range(self);
        let dom = self.dom.borrow();
        let selection = raw_sel.and_then(|range| text_selection(&dom, self.document(), range));
        let mut highlights = Vec::new();
        {
            let custom = self.highlights.borrow();
            let mut order: Vec<&crate::highlights::CustomHighlight> = custom.iter().collect();
            order.sort_by_key(|highlight| highlight.priority);
            for highlight in order {
                let mut ranges = Vec::new();
                for range in &highlight.ranges {
                    let pts = range.points();
                    if !is_valid_highlight_range(&dom, self.document(), pts, matches!(range, crate::highlights::HighlightRange::Static(..))) {
                        continue;
                    }
                    if let Some(sel) = text_selection(&dom, self.document(), pts) {
                        ranges.push(sel);
                    }
                }
                if !ranges.is_empty() {
                    highlights.push((Some(highlight.name.clone()), ranges));
                }
            }
            let target: Vec<_> = self
                .target_text
                .borrow()
                .iter()
                .filter_map(|owner| text_selection(&dom, self.document(), (owner.live.start(), owner.live.end())))
                .collect();
            if !target.is_empty() {
                highlights.push((None, target));
            }
        }
        (selection, highlights)
    }
}

fn snapshot_of(
    dom: &pyro_dom::Dom,
    layout: &pyro_dom::layout::Layout,
    document: NodeId,
    base_url: &str,
    mark: Option<(NodeId, &str)>,
    form: Form,
    keyed: &[u64],
) -> RenderSnapshot {
    {
        let style = layout.style();
        let base = url::Url::parse(base_url).ok();
        let sheets = std::cell::RefCell::new(HashMap::new());
        let style_text = |owner: NodeId| style.sheet_text(&dom, owner).map(str::to_owned);
        let stylesheet_href = |link: NodeId| {
            let text = style.sheet_text(&dom, link)?;
            // pyro: the sheet's own URL, its response's after redirects (its URLs resolve
            // against it), else its href.
            let url = style.sheet_base_url(&dom, link, base.as_ref()?.as_str())?;
            sheets.borrow_mut().insert(dom.sheet_key(link), text.to_owned());
            Some(url)
        };
        let adopted = |scope: NodeId| style.adopted_sheets(scope);
        let opts = RenderHtml {
            style_text: &style_text,
            stylesheet_href: &stylesheet_href,
            mark,
            adopted: style.has_adopted().then_some(&adopted as _),
        };
        let (html, tree) = match form {
            Form::Html => {
                (
                dom.render_html_keyed(document, &opts, &layout.scrolled_elements(), &layout.sticky_offsets(dom), keyed)
                    .unwrap_or_default(),
                None,
            )
            }
            Form::Tree => (String::new(), Some(dom.render_tree(document, &opts).unwrap_or_default())),
            Form::None => (String::new(), None),
        };
        let viewport = layout.viewport();
        RenderSnapshot {
            html,
            tree,
            sheets: sheets.into_inner(),
            width: viewport.width,
            height: viewport.height,
            device_scale_factor: viewport.device_scale_factor,
            dark: viewport.color_scheme == pyro_dom::media::ColorScheme::Dark,
            print: viewport.print,
            scroll_x: layout.scroll_x() as f64,
            scroll_y: layout.scroll_y() as f64,
            element_scroll: layout.scrolled_elements(),
            sticky_offsets: layout.sticky_offsets(dom),
            scroll_targets: layout.scroll_targets(dom),
            popover_anchors: dom.popover_anchor_keys(),
            canvas_drawn_transforms: Vec::new(),
            hovered: dom.hovered(document).map(pyro_dom::snapshot::render_key),
            focused: dom.focused(document).ok().flatten().map(pyro_dom::snapshot::render_key),
            active: dom.activated(document).map(pyro_dom::snapshot::render_key),
            focus_visible: dom.focus_visible(document),
            vertical_scroll_disabled: dom.vertical_scroll_disabled(document),
            navigation_urls: dom.navigation_urls().clone(),
            canvases: Vec::new(),
            tainting_canvases: Vec::new(),
            xml_document: dom.is_xml_document(document),
            iso_8859_8: dom.is_iso_8859_8(document),
            charset: Some(dom.charset(document).to_owned()),
            quirks_mode: dom.is_quirks_mode(document),
            limited_quirks_mode: dom.is_limited_quirks_mode(document),
            content_language: dom.content_language(document).map(str::to_owned),
            nonce: dom.frame_table(document).nonce,
            registered_properties: layout
                .style()
                .registered_properties()
                .iter()
                .map(|p| (p.name.clone(), p.syntax.clone(), p.inherits, p.initial_value.clone()))
                .collect(),
            selection: None,
            highlights: Vec::new(),
            control_selection: None,
            selected_replaced: Vec::new(),
            highlighted_replaced: Vec::new(),
            frame_highlights: Vec::new(),
            caret: None,
            url_target: None,
        }
    }
}

/// The caret as a renderer paints it ([`RenderSnapshot::caret`]): a collapsed selection in
/// editable content (while no other element has focus), at the text there (the start of the text after it, else the end
/// of the text before it), or the element it is in when no text is next to it (an empty host).
fn caret_point(
    dom: &pyro_dom::Dom,
    document: NodeId,
    (start, end): (crate::editing::Point, crate::editing::Point),
) -> Option<(u64, u32)> {
    use crate::editing::{deep_backward, deep_forward, editing_host, is_text};
    if start != end {
        return None;
    }
    // Chromium paints the caret of a collapsed selection in editable content while no other
    // element has focus (a script's `collapse()` into an editing host does not focus it).
    let host = editing_host(dom, start.0)?;
    let focused = dom.focused(document).ok().flatten();
    let body = dom.body(document).ok().flatten();
    let root = dom.document_element(document).ok().flatten();
    if focused.is_some_and(|focused| focused != host && Some(focused) != body && Some(focused) != root) {
        return None;
    }
    let (node, offset) = if is_text(dom, start.0) {
        start
    } else {
        let forward = deep_forward(dom, start);
        let backward = deep_backward(dom, start);
        if is_text(dom, forward.0) {
            forward
        } else if is_text(dom, backward.0) {
            backward
        } else if start.0 == backward.0 {
            start
        } else {
            (backward.0, 0)
        }
    };
    Some((pyro_dom::snapshot::render_key(node), offset))
}

/// The document selection as a renderer paints it ([`RenderSnapshot::selection`]): each end in
/// the text at it (a start between nodes moves forward to the start of the next rendered text, an
/// end back to the end of the one before), as the render key of a text node and an offset in
/// UTF-16 code units of its data. `None` when the selection is collapsed or holds no rendered
/// text. Text the render tree leaves out or replaces (in `<script>`, `<noscript>`, `<template>`,
/// frames, `<style>`, `<textarea>`, permission elements) is passed over.
/// Flat-tree (composed) descendants of `root`, stepping into shadow roots and `<slot>` assigned
/// nodes so selections crossing shadow boundaries find text and replaced elements in paint order.
fn flat_descendants(dom: &pyro_dom::Dom, root: NodeId) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if id != root {
            out.push(id);
        }
        if let Ok(Some(sr)) = dom.shadow_root(id) {
            if let Ok(children) = dom.children(sr) {
                let v: Vec<_> = children.collect();
                for c in v.into_iter().rev() {
                    stack.push(c);
                }
            }
            continue;
        }
        if crate::editing::local(dom, id) == "slot" {
            if let Ok(assigned) = dom.assigned_nodes(id, false) {
                if !assigned.is_empty() {
                    for c in assigned.into_iter().rev() {
                        stack.push(c);
                    }
                    continue;
                }
            }
        }
        if let Ok(children) = dom.children(id) {
            let v: Vec<_> = children.collect();
            for c in v.into_iter().rev() {
                stack.push(c);
            }
        }
    }
    out
}

fn compare_points(dom: &pyro_dom::Dom, a: crate::editing::Point, b: crate::editing::Point) -> i8 {
    crate::range::composed_order(dom, a, b).unwrap_or_else(|_| crate::range::compare_boundary_points_dom(dom, a, b))
}

/// The replaced elements (`img`, `video`, `canvas`) inside the selection `start..end`: their
/// render keys.
fn replaced_in(dom: &pyro_dom::Dom, document: NodeId, (start, end): (crate::editing::Point, crate::editing::Point)) -> Vec<u64> {
    use crate::editing::local;
    if start == end {
        return Vec::new();
    }
    let has_shadow = dom.shadow_root_count() > 0;
    let nodes: Vec<NodeId> = if has_shadow {
        flat_descendants(dom, document)
    } else {
        dom.descendants(document).ok().into_iter().flatten().collect()
    };
    nodes
        .into_iter()
        .filter(|&n| matches!(local(dom, n).as_str(), "img" | "video" | "canvas"))
        .filter(|&n| {
            let Some(parent) = dom.parent(n).ok().flatten() else { return false };
            let Some(index) = dom.children(parent).ok().and_then(|mut c| c.position(|c| c == n)) else { return false };
            let (before, after) = ((parent, index as u32), (parent, index as u32 + 1));
            compare_points(dom, start, before) <= 0 && compare_points(dom, after, end) <= 0
        })
        .map(pyro_dom::snapshot::render_key)
        .collect()
}

/// CSS Highlight API § 4.2 range validity check: endpoints must belong to `document`'s tree
/// (cross-document ranges in a shared `Highlight` are ignored in other documents), and for a
/// `StaticRange`, offsets must be within container bounds and `start` strictly before `end`.
fn is_valid_highlight_range(
    dom: &pyro_dom::Dom,
    document: NodeId,
    (start, end): (crate::editing::Point, crate::editing::Point),
    is_static: bool,
) -> bool {
    use crate::editing::len;
    use crate::range::compare_boundary_points_dom as compare;
    if start == end {
        return false;
    }
    let root_of = |mut n: NodeId| {
        while let Ok(Some(p)) = dom.parent(n) {
            n = p;
        }
        n
    };
    let start_root = root_of(start.0);
    let end_root = root_of(end.0);
    if start_root != end_root {
        return false;
    }
    if start_root != document {
        // Must be inside a shadow tree connected to THIS `document` (not another iframe's document).
        if !dom.is_connected(start.0).unwrap_or(false) || dom.owner_document(start.0).ok().flatten() != Some(document) {
            return false;
        }
    }
    if is_static && (start.1 > len(dom, start.0) || end.1 > len(dom, end.0)) {
        return false;
    }
    compare(dom, start, end) < 0
}

fn text_selection(
    dom: &pyro_dom::Dom,
    document: NodeId,
    (start, end): (crate::editing::Point, crate::editing::Point),
) -> Option<((u64, u32), (u64, u32))> {
    use crate::editing::{deep_backward, deep_forward, is_text, len, local};
    if start == end {
        return None;
    }
    let rendered = |text: NodeId| {
        let mut current = dom.parent(text).ok().flatten();
        while let Some(node) = current {
            if matches!(
                local(dom, node).as_str(),
                "script"
                    | "noscript"
                    | "template"
                    | "iframe"
                    | "frame"
                    | "style"
                    | "textarea"
                    | "geolocation"
                    | "install"
                    | "usermedia"
                    | "camera"
                    | "microphone"
            ) {
                return false;
            }
            current = dom.parent(node).ok().flatten();
        }
        true
    };
    let has_shadow = dom.shadow_root_count() > 0;
    let all_texts: Vec<NodeId> = if has_shadow {
        flat_descendants(dom, document).into_iter().filter(|&n| is_text(dom, n) && rendered(n)).collect()
    } else {
        dom.descendants(document).ok().into_iter().flatten().filter(|&n| is_text(dom, n) && rendered(n)).collect()
    };
    let first = deep_forward(dom, start);
    let first = match is_text(dom, first.0) && rendered(first.0) {
        true => first,
        false => (*all_texts.iter().find(|&&t| compare_points(dom, (t, 0), start) >= 0)?, 0),
    };
    let last = deep_backward(dom, end);
    let last = match is_text(dom, last.0) && rendered(last.0) {
        true => last,
        false => {
            let text = *all_texts.iter().filter(|&&t| compare_points(dom, (t, len(dom, t)), end) <= 0).last()?;
            (text, len(dom, text))
        }
    };
    (compare_points(dom, first, last) < 0)
        .then(|| ((pyro_dom::snapshot::render_key(first.0), first.1), (pyro_dom::snapshot::render_key(last.0), last.1)))
}
