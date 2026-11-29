//! Document-owned style sheets: linked ones, fetched here, and the sheets of
//! `<style>` elements, which get `load` (or `error`) once processed, after
//! the `@import`s they start with are fetched. Transport completion never
//! owns the document.
use crate::frames::FrameKey;
use crate::loader::ResourceNode;
use crate::{Browser, FetchRequest, LoaderId, Page, Resource, ResourceCancellation, ResourceKind};
use pyro_dom::script::{ResourceEvent, ResourceKind as DomResourceKind, ResourceReason};
use pyro_dom::NodeId;
use pyro_runtime::TaskSource;
use pyro_webapi::PageDom;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

pub(crate) const MAX_SHEET_BYTES: usize = 4 * 1024 * 1024;
const MAX_DOCUMENT_BYTES: usize = 16 * 1024 * 1024;
const MAX_SHEETS: usize = 128;
/// `@import` nesting a `<style>` waits for (Blitz lays out as deep).
const MAX_IMPORT_DEPTH: usize = 16;
/// Imported sheets fetched for one `<style>`, nested ones included.
const MAX_STYLE_IMPORTS: usize = 64;

struct Sheet {
    node: Rc<ResourceNode>,
    url: String,
    /// What CSSOM `href` reports for the sheet: the link's `href` as the document resolves it
    /// (its encoding applies), taken when the request starts.
    shown_href: String,
    crossorigin: Option<String>,
    /// `integrity` metadata with a recognized hash (checked on completion).
    integrity: Option<String>,
    generation: u64,
    pending: bool,
    parser_inserted: bool,
    bytes: usize,
    cancel: Option<ResourceCancellation>,
}
/// A `<style>` whose sheet's `@import`s are being fetched.
struct StyleImports {
    _node: Rc<ResourceNode>,
    /// Its processing (a new one, for new text, drops this one).
    generation: u64,
    /// Fetches not finished, nested imports included.
    pending: usize,
    /// Fetches started, nested imports included.
    started: usize,
    /// An import of the sheet itself failed (one of an imported sheet does
    /// not count, as in Chromium): the element gets `error`.
    failed: bool,
    /// Blocks the parser's scripts while pending (HTML "contributes a
    /// script-blocking style sheet").
    script_blocking: bool,
    /// Dropping one stops its request (and lets go of its mark in flight).
    cancels: Vec<Option<ResourceCancellation>>,
    /// The layout slots this sheet's fetches marked in flight (key, generation of the mark): failed
    /// by `window.stop()` (`Browser::abort_style_imports`) and when its media stop applying.
    marks: Vec<(pyro_dom::layout::LayoutBodyKey, u64)>,
    /// The sheet is a `<link rel=stylesheet>`'s: any import that fails or is not CSS, however
    /// deep, makes its event `error` (as browsers do for links).
    link: bool,
}

#[derive(Default)]
pub(crate) struct Stylesheets {
    entries: HashMap<NodeId, Sheet>,
    generation: u64,
    bytes: usize,
    /// `<style>` elements with a processed CSS sheet (connected, a CSS
    /// `type`): a `type` change processes one that had none.
    styles: HashSet<NodeId>,
    /// `<style>` elements waiting for their `@import`s.
    style_imports: HashMap<NodeId, StyleImports>,
    /// `load` / `error` events of `<style>` elements queued and not fired
    /// yet: like the imports, they delay the document's load event.
    style_events: usize,
}

impl Stylesheets {
    pub(crate) fn pending(&self) -> usize {
        self.entries.values().filter(|s| s.pending).count()
    }
    /// `<style>` elements still to fire `load` or `error`.
    pub(crate) fn styles_pending(&self) -> bool {
        self.style_events != 0 || !self.style_imports.is_empty()
    }
    /// `<style>` events queued and not fired yet.
    pub(crate) fn style_events_queued(&self) -> bool {
        self.style_events != 0
    }
    fn remove(&mut self, node: NodeId) {
        if let Some(sheet) = self.entries.remove(&node) {
            self.bytes -= sheet.bytes;
            // Dropping the cancellation handle stops the native request.
        }
    }
    /// A link's imports no longer wanted (its sheet is replaced, disabled or gone): their fetches are
    /// cancelled and their marks in flight let go (dropping the handles does both).
    fn drop_link_imports(&mut self, node: NodeId) -> bool {
        if self.style_imports.get(&node).is_some_and(|e| e.link) {
            return self.style_imports.remove(&node).is_some_and(|e| e.script_blocking);
        }
        false
    }
    /// `window.stop()`: the imports being fetched, for the caller to fail and cancel.
    fn abort_imports(&mut self) -> Vec<(NodeId, StyleImports)> {
        std::mem::take(&mut self.style_imports).into_iter().collect()
    }
}
impl Page {
    /// Pending linked stylesheets and retained decoded CSS bytes. This is
    /// logical source accounting, not process memory or parsed-rule overhead.
    pub fn stylesheet_usage(&self) -> (usize, usize) {
        (self.stylesheets.pending(), self.stylesheets.bytes)
    }
}

/// The environment encodings of the sheet `node` links, in order: its
/// `charset` attribute (obsolete in HTML, read by Chromium), then its
/// document's encoding.
fn link_environment(bindings: &PageDom, node: NodeId) -> Vec<String> {
    let dom = bindings.dom.borrow();
    // An `xml-stylesheet` instruction's `charset` is a pseudo-attribute of its data.
    let charset = match dom.pi_stylesheet(node) {
        Some(pi) => Some(pi.charset).filter(|charset| !charset.is_empty()),
        None => dom.get_attribute(node, "charset").ok().flatten().map(str::to_owned),
    };
    drop(dom);
    charset.into_iter().chain(document_encoding(bindings)).collect()
}

/// HTML "parser-inserted" for the sheet owner `node`: a link's flag. An `xml-stylesheet`
/// instruction has none: the XML parser makes every one inserted while its document is loading
/// (a script's `createProcessingInstruction` into a loaded document is not).
fn owner_parser_inserted(bindings: &PageDom, node: NodeId) -> bool {
    let instruction = {
        let dom = bindings.dom.borrow();
        match dom.element(node) {
            Ok(e) => return e.flags & pyro_dom::node::element_flags::PARSER_INSERTED != 0,
            Err(_) => dom.pi_stylesheet(node).is_some(),
        }
    };
    instruction && bindings.ready_state(bindings.document()) == "loading"
}

/// The `media` of the sheet owner `node`: a link's attribute, or an `xml-stylesheet` instruction's
/// pseudo-attribute.
fn owner_media(dom: &pyro_dom::Dom, node: NodeId) -> String {
    match dom.pi_stylesheet(node) {
        Some(pi) => pi.media,
        None => dom.get_attribute(node, "media").ok().flatten().unwrap_or("").to_owned(),
    }
}

/// The encoding `bindings`' document was decoded with: the environment
/// encoding of the sheets its `<style>` elements import.
fn document_encoding(bindings: &PageDom) -> Option<String> {
    let dom = bindings.dom.borrow();
    dom.document_data(bindings.document()).ok().map(|d| d.charset.to_owned())
}

fn remove_sheet(page: &PageDom, node: NodeId) {
    page.apply_style_event(&ResourceEvent { node, kind: DomResourceKind::Stylesheet, reason: ResourceReason::Removed });
}

impl Browser {
    /// `restart`: the link stopped being a stylesheet link since its sheet was requested (its
    /// `rel` lost `stylesheet`), so what it links now is requested again even if it is the same.
    pub(crate) fn stylesheet_event(&mut self, page: FrameKey, node: NodeId, restart: bool) {
        let Some(state) = self.doc(page) else { return };
        let Some(bindings) = state.main_frame.page_dom.clone() else { return };
        let loader = state.main_frame.loader_id.clone();
        let referrer = state.main_frame.base_url.clone();
        // Events describe mutations; inspect the final state so several href/rel
        // writes in one task do not launch intermediate requests.
        let is_pi = bindings.dom.borrow().node_type(node).is_ok_and(|ty| ty == pyro_dom::NodeType::ProcessingInstruction);
        let config = if is_pi {
            // `<?xml-stylesheet href="..." ?>`: a processing instruction has no CORS, integrity or
            // referrer policy attribute (nor `disabled` or `blocking`).
            let dom = bindings.dom.borrow();
            dom.pi_stylesheet(node).filter(|_| dom.is_connected(node).unwrap_or(false)).and_then(|pi| {
                // The request's query is UTF-8 (as a link's; WPT resolving-urls/query-encoding
                // `?include=xml`), the sheet's `href` the document's resolution of it.
                let base = crate::loader::node_base_url(&dom, node).unwrap_or_else(|| referrer.clone());
                let url = url::Url::parse(&base).ok()?.join(&pi.href).ok()?.to_string();
                let shown = pyro_webapi::html::resolve_url(&dom, node, &pi.href);
                Some(((url, shown), None, None, None))
            })
        } else {
            let dom = bindings.dom.borrow();
            let attr = |name| dom.get_attribute(node, name).ok().flatten();
            let enabled = dom.is_connected(node).unwrap_or(false)
                && attr("rel")
                    .is_some_and(|r| r.split_ascii_whitespace().any(|v| v.eq_ignore_ascii_case("stylesheet")))
                && !dom.has_attribute(node, "disabled").unwrap_or(false)
                && attr("type").is_none_or(|v| v.is_empty() || v.eq_ignore_ascii_case("text/css"));
            enabled
                .then(|| {
                    let href = attr("href").filter(|v| !v.trim().is_empty())?;
                    // `<base href>` aware; the referrer stays the frame's URL.
                    let base = crate::loader::node_base_url(&dom, node).unwrap_or_else(|| referrer.clone());
                    let url = url::Url::parse(&base).ok()?.join(href).ok()?.to_string();
                    let shown = pyro_webapi::html::resolve_url(&dom, node, href);
                    Some((
                        (url, shown),
                        attr("crossorigin").map(str::to_owned),
                        attr("integrity").filter(|v| !pyro_webapi::sri::is_empty(v)).map(str::to_owned),
                        crate::loader::element_referrer_policy(&dom, node),
                    ))
                })
                .flatten()
        };
        let Some(((url, shown_href), crossorigin, integrity, referrer_policy)) = config else {
            drop(state);
            // (Its imports go with it: cancelled, their marks in flight let go, `release_pending`.)
            let blocked_scripts = {
                let mut doc = self.doc_mut(page).expect("page");
                doc.stylesheets.remove(node);
                doc.stylesheets.drop_link_imports(node)
            };
            bindings.unblock_rendering(node);
            if blocked_scripts {
                // (Its imports blocked the parser's scripts: they go on.)
                self.queue_stylesheets_changed(page, loader.clone());
            }
            // No longer a stylesheet link: its next sheet is a new object at its own location.
            bindings.set_sheet_href(node, None);
            remove_sheet(&bindings, node);
            self.queue_stylesheets_changed(page, loader);
            return;
        };
        if !restart
            && state
                .stylesheets
                .entries
                .get(&node)
                .is_some_and(|s| s.url == url && s.crossorigin == crossorigin && s.integrity == integrity)
        {
            // pyro: an unchanged sheet whose media no longer match applies nothing: what its imports
            // marked in flight is failed for the layout (their requests go on, and give their bodies when
            // they come, which the layout takes then: `provide_layout_body`), so the layout, which meets
            // them in the sheet's text, neither waits for a sheet it does not use nor asks for them itself.
            let applies = {
                let dom = bindings.dom.borrow();
                let media = owner_media(&dom, node);
                media.is_empty() || pyro_dom::media::matches(&media, &bindings.viewport())
            };
            if !applies {
                let slots = self.layout_bodies(page.page);
                drop(state);
                if let (Some(slots), Some(mut doc)) = (slots, self.doc_mut(page)) {
                    if let Some(imports) = doc.stylesheets.style_imports.get_mut(&node) {
                        for (key, generation) in std::mem::take(&mut imports.marks) {
                            slots.fail_request(&key, Some(generation));
                        }
                    }
                }
            }
            return;
        }
        drop(state);
        let mut guard = self.doc_mut(page).expect("page");
        let sheets = &mut guard.stylesheets;
        // (A replaced sheet's imports: cancelled, their marks let go.)
        sheets.drop_link_imports(node);
        let replacing = sheets.entries.contains_key(&node);
        sheets.remove(node);
        if !replacing && sheets.entries.len() >= MAX_SHEETS {
            // Do not retain another sheet or start unbounded transport work.
            drop(guard);
            self.stylesheet_error_task(page, loader, bindings, node);
            return;
        }
        if bindings.dom.borrow_mut().add_ref(node).is_err() {
            return;
        }
        let hold = Rc::new(ResourceNode { dom: bindings.dom.clone(), node });
        sheets.generation += 1;
        let generation = sheets.generation;
        sheets.entries.insert(
            node,
            Sheet {
                node: hold,
                url: url.clone(),
                shown_href,
                crossorigin: crossorigin.clone(),
                integrity: integrity.clone(),
                generation,
                parser_inserted: owner_parser_inserted(&bindings, node),
                pending: true,
                bytes: 0,
                cancel: None,
            },
        );
        drop(guard);
        // HTML "block rendering": a stylesheet the parser inserted blocks
        // implicitly, any other one through `blocking=render`; both only
        // when their media matches. `finish_stylesheet` unblocks.
        let blocker = {
            let dom = bindings.dom.borrow();
            let attr = |name| dom.get_attribute(node, name).ok().flatten();
            let media = owner_media(&dom, node);
            let media = media.as_str();
            let parser_inserted = owner_parser_inserted(&bindings, node);
            let explicit =
                attr("blocking").is_some_and(|v| v.split_ascii_whitespace().any(|t| t.eq_ignore_ascii_case("render")));
            if !(media.is_empty() || pyro_dom::media::matches(media, &bindings.viewport())) {
                None
            } else if parser_inserted {
                Some(pyro_webapi::RenderBlocker::Implicit)
            } else {
                explicit.then_some(pyro_webapi::RenderBlocker::Explicit)
            }
        };
        if let Some(blocker) = blocker {
            bindings.block_rendering(node, blocker);
        }
        // Reserve a cascade slot now; completion order must not reorder sheets.
        bindings.reserve_stylesheet(node);
        let weak = Rc::downgrade(&bindings);
        let cors = crossorigin.is_some();
        let finish = move |b: &mut Browser, result: Result<Resource, String>| {
            let Some(bindings) = weak.upgrade() else { return };
            // SRI: a mismatching (or opaque) response is a network error.
            let result = result.and_then(|mut r| {
                let origin = b.doc(page).map(|p| p.main_frame.origin.clone()).unwrap_or_default();
                // pyro: its tainting, which the sheet's origin-clean flag follows (CSSOM).
                r.opaque = crate::loader::is_opaque(&r, cors, &origin);
                match crate::loader::integrity_error(&r, integrity.as_deref(), cors, &origin) {
                    Some(e) => {
                        b.report_console_error(page, &e);
                        Err(e)
                    }
                    None => Ok(r),
                }
            });
            b.finish_stylesheet(page, &loader, &bindings, node, generation, result);
        };
        let Some(resource_loader) = self.loader_for(page) else {
            self.scheduler().post(TaskSource::Networking, move |b| finish(b, Err("no resource loader".into())));
            return;
        };
        let frame = self.doc(page).expect("page").main_frame.clone();
        let mut request = FetchRequest {
            csp: None,
            required_csp: None,
            required_connection_allowlist: None,
            initiator_origin: None,
            purpose: None,
            parser_priority: blocker.is_some(),
            credentials: None,
            post: None,
            url,
            kind: ResourceKind::Stylesheet,
            page: page.page,
            referrer: Some(referrer),
            referrer_policy,
            frame_id: Some(frame.id.0.clone()),
            loader_id: Some(frame.loader_id.0.clone()),
            crossorigin,
            initiator: Some(pyro_webapi::resource_timing::Initiator::Link),
            module: None,
            part: None,
            accept_signature: None,
        };
        // CSP `style-src-elem`, with the link's nonce.
        let Some(finish) = self.element_csp_check(page, &mut request, node, Box::new(finish)) else { return };
        let cancel = self.fetch_document_resource(page, &resource_loader, request, finish);
        if let Some(mut sheet) = self.doc_mut(page).and_then(|p| p.filter_map(|p| p.stylesheets.entries.get_mut(&node)))
        {
            sheet.cancel = cancel;
        }
    }

    fn finish_stylesheet(
        &mut self,
        page: FrameKey,
        loader: &LoaderId,
        bindings: &Rc<PageDom>,
        node: NodeId,
        generation: u64,
        result: Result<Resource, String>,
    ) {
        self.drain_dom_resources(page);
        let Some(mut state) = self.doc_mut(page).filter(|p| &p.main_frame.loader_id == loader) else { return };
        let document_url = state.main_frame.url.clone();
        let sheets = &mut state.stylesheets;
        let Some(sheet) = sheets.entries.get_mut(&node).filter(|s| s.generation == generation && s.pending) else {
            return;
        };
        if let Some(cancel) = sheet.cancel.take() {
            cancel.disarm();
        }
        sheet.pending = false;
        let request_url = sheet.shown_href.clone();
        let parser_inserted = sheet.parser_inserted;
        let environment = link_environment(bindings, node);
        let quirks = bindings.dom.borrow().is_quirks_mode(bindings.document());
        let sheet_url = result.as_ref().map(|r| r.url.clone()).unwrap_or_default();
        // pyro: a CORS-cross-origin response's sheet is not origin-clean (CSSOM), nor (as
        // Chrome) a network error's, which is no CORS-same-origin response either.
        let opaque = result.as_ref().map_or(true, |r| r.opaque);
        // pyro: its response's `Referrer-Policy`, which the sheet's own requests follow (carried
        // to its imports and, on the link in the snapshot, to its `url()`s; never by URL).
        let sheet_policy = result.as_ref().ok().and_then(|r| r.referrer_policy);
        let text = result
            .ok()
            .filter(|r| {
                (200..300).contains(&r.status)
                    && stylesheet_mime_ok(r, quirks, &document_url)
                    && r.body.len() <= MAX_SHEET_BYTES
            })
            .map(|r| {
                let environment: Vec<&str> = environment.iter().map(String::as_str).collect();
                pyro_dom::cssom::decode_stylesheet(&r.body, r.charset.as_deref(), &environment).0.into_owned()
            });
        let text = text.filter(|t| t.len() <= MAX_SHEET_BYTES && t.len() <= MAX_DOCUMENT_BYTES - sheets.bytes);
        let ok = text.is_some();
        bindings.set_sheet_href(node, Some(&request_url));
        // The `@import`s the sheet starts with: its event waits for them (HTML: a sheet's
        // critical subresources).
        let imports: Vec<pyro_dom::cssom::ImportRequest> = text.as_deref().map_or_else(Vec::new, |text| {
            let base = url::Url::parse(&sheet_url).ok();
            resolve_imports(pyro_dom::cssom::leading_import_requests(text), base.as_ref())
        });
        if let Some(text) = text {
            sheet.bytes = text.len();
            sheets.bytes += text.len();
            bindings.set_sheet_response(node, !opaque);
            // pyro: at its URL after redirects, which its URLs resolve against.
            bindings.set_stylesheet_response(node, &sheet_url, &text, sheet_policy.map(|p| p.as_str()));
        } else {
            bindings.set_sheet_response(node, !opaque);
            remove_sheet(bindings, node);
        }
        drop(state);
        bindings.unblock_rendering(node);
        if !imports.is_empty() && bindings.dom.borrow_mut().add_ref(node).is_ok() {
            let hold = Rc::new(ResourceNode { dom: bindings.dom.clone(), node });
            // HTML: the `@import`s are the sheet's critical subresources, so a parser-inserted
            // link of matching media keeps blocking the parser's scripts until they are loaded
            // (WPT the-script-element/execution-timing/106-import.html, 150-import.html).
            let script_blocking = parser_inserted && {
                let dom = bindings.dom.borrow();
                let media = owner_media(&dom, node);
                media.is_empty() || pyro_dom::media::matches(&media, &bindings.viewport())
            };
            let generation = {
                let Some(mut doc) = self.doc_mut(page) else { return };
                let sheets = &mut doc.stylesheets;
                sheets.generation += 1;
                let generation = sheets.generation;
                sheets.style_imports.insert(
                    node,
                    StyleImports {
                        _node: hold,
                        generation,
                        pending: 0,
                        started: 0,
                        failed: false,
                        script_blocking,
                        cancels: Vec::new(),
                        marks: Vec::new(),
                        link: true,
                    },
                );
                generation
            };
            let environment = document_encoding(bindings).unwrap_or_default();
            for import in imports {
                // pyro: under this sheet object (its node and generations), not the node alone.
                let parent = pyro_webapi::css::current_sheet_parent_identity(bindings, node);
                // (The import goes under the sheet's own response policy, else the document's: the same rule as
                // the renderer's request for it, `blitz-dom` `import_fetch_options`, so the two are one request.)
                self.fetch_style_import(page, loader, node, generation, import, 1, &sheet_url, sheet_policy, &parent, &environment);
            }
            self.style_imports_settled(page, loader, node);
            self.stylesheets_changed(page);
            return;
        }
        // This callback is already a later owner-thread task. No DOM/state
        // borrow survives dispatch into JavaScript.
        pyro_webapi::lifecycle::resource_loaded(bindings, node, ok);
        self.stylesheets_changed(page);
    }

    fn stylesheet_error_task(&self, page: FrameKey, loader: LoaderId, bindings: Rc<PageDom>, node: NodeId) {
        // pyro: a rejected link (at the sheet limit) has a new, failed response too: a sheet object
        // got before is detached (`PageDom::set_sheet_response`, the one place generations advance).
        bindings.set_sheet_response(node, false);
        if bindings.dom.borrow_mut().add_ref(node).is_err() {
            return;
        }
        let hold = ResourceNode { dom: bindings.dom.clone(), node };
        let weak = Rc::downgrade(&bindings);
        self.scheduler().post(TaskSource::Networking, move |b| {
            let _pin = &hold;
            if b.doc(page).is_some_and(|p| p.main_frame.loader_id == loader) {
                if let Some(bindings) = weak.upgrade() {
                    pyro_webapi::lifecycle::resource_loaded(&bindings, hold.node, false);
                }
            }
        });
    }

    fn queue_stylesheets_changed(&self, page: FrameKey, loader: LoaderId) {
        self.scheduler().post(TaskSource::Networking, move |b| {
            if b.doc(page).is_some_and(|p| p.main_frame.loader_id == loader) {
                b.stylesheets_changed(page);
            }
        });
    }

    pub(crate) fn stylesheets_block_scripts(&self, page: FrameKey) -> bool {
        let Some(p) = self.doc(page) else { return false };
        if p.stylesheets.style_imports.values().any(|s| s.script_blocking) {
            return true;
        }
        let Some(bindings) = &p.main_frame.page_dom else { return false };
        let dom = bindings.dom.borrow();
        p.stylesheets.entries.values().any(|sheet| {
            (sheet.pending || p.stylesheets.style_imports.get(&sheet.node.node).is_some_and(|imports| imports.link)) && sheet.parser_inserted && {
                let media = owner_media(&dom, sheet.node.node);
                media.is_empty() || pyro_dom::media::matches(&media, &bindings.viewport())
            }
        })
    }

    /// HTML "update a style block" for the `<style>` `node`, whose text,
    /// `type` or connection changed (`reason`; the style engine has its
    /// text already). A connected one of a CSS `type` gets `load` in a later
    /// task, once the `@import`s its sheet starts with (and theirs) are
    /// fetched, or `error` when one of its own fails, as in Chromium: there
    /// each processing (insertion, a text or `type` change; not a `media`
    /// change) fires one, and the parser's element is processed when it is
    /// popped. While its imports load, a parser-inserted element blocks the
    /// parser's scripts and (media matching) rendering. Returns whether the
    /// element was processed.
    pub(crate) fn style_element_event(&mut self, page: FrameKey, node: NodeId, reason: ResourceReason) -> bool {
        let Some(state) = self.doc(page) else { return false };
        let Some(bindings) = state.main_frame.page_dom.clone() else { return false };
        let loader = state.main_frame.loader_id.clone();
        let had_sheet = state.stylesheets.styles.contains(&node);
        drop(state);
        let processing = {
            let dom = bindings.dom.borrow();
            let attr = |name| dom.get_attribute(node, name).ok().flatten();
            let flags = dom.element(node).map_or(0, |e| e.flags);
            let css = reason != ResourceReason::Removed
                && dom.is_connected(node).unwrap_or(false)
                && attr("type").is_none_or(|t| t.is_empty() || t.eq_ignore_ascii_case("text/css"));
            if !css {
                None
            } else if flags & pyro_dom::node::element_flags::STYLE_PARSING != 0
                || (reason == ResourceReason::AttrChanged && had_sheet)
            {
                // Its text is still coming, or an attribute other than a
                // `type` that made it CSS changed.
                return false;
            } else {
                let base = crate::loader::node_base_url(&dom, node).unwrap_or_default();
                let base = url::Url::parse(&base).ok();
                let urls = resolve_imports(
                    pyro_dom::cssom::leading_import_requests(&dom.child_text_content(node)),
                    base.as_ref(),
                );
                let media = attr("media").unwrap_or("");
                let media_matches = media.is_empty() || pyro_dom::media::matches(media, &bindings.viewport());
                let parser_inserted = flags & pyro_dom::node::element_flags::PARSER_INSERTED != 0;
                let explicit = attr("blocking")
                    .is_some_and(|v| v.split_ascii_whitespace().any(|t| t.eq_ignore_ascii_case("render")));
                let blocker = match (media_matches, parser_inserted, explicit) {
                    (false, ..) => None,
                    (true, true, _) => Some(pyro_webapi::RenderBlocker::Implicit),
                    (true, false, explicit) => explicit.then_some(pyro_webapi::RenderBlocker::Explicit),
                };
                Some((urls, parser_inserted && media_matches, blocker))
            }
        };
        let previous = {
            let Some(mut doc) = self.doc_mut(page) else { return false };
            let sheets = &mut doc.stylesheets;
            if processing.is_some() {
                sheets.styles.insert(node);
            } else {
                sheets.styles.remove(&node);
            }
            sheets.style_imports.remove(&node)
        };
        if let Some(previous) = &previous {
            bindings.unblock_rendering(node);
            if previous.script_blocking {
                self.queue_stylesheets_changed(page, loader.clone());
            }
        }
        let Some((urls, script_blocking, blocker)) = processing else { return false };
        // pyro: CSP (`style-src-elem`, its nonce and text): a blocked style block has no sheet,
        // imports nothing and blocks nothing; its element gets `error` (as Chrome).
        if !pyro_webapi::csp::style_element_allowed(&bindings, node) {
            self.queue_style_event(page, loader, &bindings, node, false);
            return true;
        }
        if urls.is_empty() {
            self.queue_style_event(page, loader, &bindings, node, true);
            return true;
        }
        if bindings.dom.borrow_mut().add_ref(node).is_err() {
            return false;
        }
        let hold = Rc::new(ResourceNode { dom: bindings.dom.clone(), node });
        let generation = {
            let Some(mut doc) = self.doc_mut(page) else { return false };
            let sheets = &mut doc.stylesheets;
            sheets.generation += 1;
            let generation = sheets.generation;
            sheets.style_imports.insert(
                node,
                StyleImports {
                    _node: hold,
                    generation,
                    pending: 0,
                    started: 0,
                    failed: false,
                    script_blocking,
                    cancels: Vec::new(),
                    marks: Vec::new(),
                    link: false,
                },
            );
            generation
        };
        if let Some(blocker) = blocker {
            bindings.block_rendering(node, blocker);
        }
        let referrer = self.doc(page).map(|p| p.main_frame.url.clone()).unwrap_or_default();
        let environment = document_encoding(&bindings).unwrap_or_default();
        for import in urls {
            // (A `<style>`'s imports: the document's policy.)
            let parent = pyro_webapi::css::current_sheet_parent_identity(&bindings, node);
            self.fetch_style_import(page, &loader, node, generation, import, 1, &referrer, None, &parent, &environment);
        }
        self.style_imports_settled(page, &loader, node);
        true
    }

    /// `window.stop()`: every import still being fetched is cancelled (HTML "stop loading"), its mark in
    /// flight let go, and what it blocked goes on.
    pub(crate) fn abort_style_imports(&mut self, page: FrameKey) {
        let Some(mut doc) = self.doc_mut(page) else { return };
        let aborted = doc.stylesheets.abort_imports();
        let bindings = doc.main_frame.page_dom.clone();
        drop(doc);
        let slots = self.layout_bodies(page.page);
        for (node, imports) in aborted {
            // A cancelled load is a failed one for the layout, which meets the import in the sheet's text
            // and must not ask for it again (a capture would wait for that second request).
            if let Some(slots) = &slots {
                for (key, generation) in &imports.marks {
                    slots.fail_request(key, Some(*generation));
                }
            }
            let blocked = imports.script_blocking;
            drop(imports);
            if let Some(bindings) = &bindings {
                bindings.unblock_rendering(node);
            }
            if blocked {
                if let Some(loader) = self.doc(page).map(|d| d.main_frame.loader_id.clone()) {
                    self.queue_stylesheets_changed(page, loader);
                }
            }
        }
    }

    /// Fetches one sheet a `<style>`'s sheet imports, `depth` imports deep;
    /// `environment` is the importing sheet's encoding.
    #[allow(clippy::too_many_arguments)]
    fn fetch_style_import(
        &mut self,
        page: FrameKey,
        loader: &LoaderId,
        node: NodeId,
        generation: u64,
        import: pyro_dom::cssom::ImportRequest,
        depth: usize,
        referrer: &str,
        // pyro: the importing sheet's own response policy (from that sheet, never by URL).
        parent_policy: Option<pyro_net::ReferrerPolicy>,
        // pyro: the importing sheet object's identity (`cssom::imported_sheet_key`).
        parent: &str,
        environment: &str,
    ) {
        let url = import.url.clone();
        let index = {
            let Some(mut doc) = self.doc_mut(page) else { return };
            let Some(entry) = doc.stylesheets.style_imports.get_mut(&node).filter(|e| e.generation == generation)
            else {
                return;
            };
            if entry.started >= MAX_STYLE_IMPORTS {
                return;
            }
            entry.started += 1;
            entry.pending += 1;
            entry.cancels.push(None);
            entry.cancels.len() - 1
        };
        let finish_loader = loader.clone();
        let finish_url = url.clone();
        let environment = environment.to_owned();
        // pyro: a modified import's request URL modifiers (CSS Values 5 § 4.5.4): its mode, its
        // integrity check (a response failing it is a failed import) and its referrer policy.
        let cors = import.cross_origin.is_some();
        let integrity = import.integrity.clone();
        // pyro: under the sheet that imports it (its own request key is unique per parent).
        let request_key = pyro_dom::cssom::imported_sheet_key(parent, &pyro_dom::cssom::import_key(&url, &import));
        let document_origin = self.doc(page).map(|p| p.main_frame.origin.clone()).unwrap_or_else(|| "null".into());
        // pyro: the layout body key of the request as sent (set below, once it is built).
        // (With the generation of its mark in flight, `SubresourceBodies::start_request`.)
        let layout_key: Rc<std::cell::RefCell<Option<(pyro_dom::layout::LayoutBodyKey, Option<u64>)>>> = Rc::default();
        let finish_layout_key = layout_key.clone();
        let finish = move |b: &mut Browser, result: Result<Resource, String>| {
            let layout_key = finish_layout_key.borrow_mut().take();
            let result = result.and_then(|mut r| {
                // pyro: its tainting, which the sheet's origin-clean flag follows (CSSOM).
                r.opaque = crate::loader::is_opaque(&r, cors, &document_origin);
                match crate::loader::integrity_error(&r, integrity.as_deref(), cors, &document_origin) {
                    Some(message) => Err(message),
                    None => Ok(r),
                }
            });
            b.style_import_done(
                page,
                &finish_loader,
                node,
                generation,
                index,
                depth,
                &finish_url,
                &environment,
                result,
                &request_key,
                layout_key,
            );
        };
        let Some(resource_loader) = self.loader_for(page) else {
            self.scheduler().post(TaskSource::Networking, move |b| finish(b, Err("no resource loader".into())));
            return;
        };
        let Some(frame) = self.doc(page).map(|p| p.main_frame.clone()) else { return };
        // The parent sheet is the import's referrer, whatever its mode (as Blink sends a style
        // sheet's requests).
        let referrer = referrer.to_owned();

        let request = FetchRequest {
            csp: None,
            required_csp: None,
            required_connection_allowlist: None,
            initiator_origin: None,
            purpose: None,
            parser_priority: self.stylesheets_block_scripts(page),
            credentials: None,
            post: None,
            url,
            kind: ResourceKind::Stylesheet,
            page: page.page,
            referrer: Some(referrer),
            // (Else the parent sheet's `Referrer-Policy`, as Chrome sends a sheet's requests.)
            referrer_policy: import
                .referrer_policy
                .as_deref()
                .and_then(pyro_net::ReferrerPolicy::parse)
                .or(parent_policy),
            frame_id: Some(frame.id.0.clone()),
            loader_id: Some(frame.loader_id.0.clone()),
            crossorigin: import.cross_origin.clone(),
            initiator: Some(pyro_webapi::resource_timing::Initiator::Css),
            module: None,
            part: None,
            accept_signature: None,
        };
        let key = crate::layout_key_of(&frame, &request, import.integrity.as_deref());
        // pyro: this request is the import's one: marked in flight before it is queued or sent, so the
        // document's layout, which meets the same import in the sheet's text, does not make a second
        // request for it (it waits for this body, `Browser::provide_layout_body`).
        let started = if request.url.starts_with("http") {
            // (A mark a cancelled load failed is started again: a sheet added after `window.stop()` loads.)
            self.layout_bodies(page.page).and_then(|bodies| bodies.start_request(&key).or_else(|| bodies.restart_failed(&key)))
        } else {
            None
        };
        let mark = Some((key.clone(), started));
        *layout_key.borrow_mut() = Some((key.clone(), started));
        let cancel = self.fetch_document_resource(page, &resource_loader, request, Box::new(finish));
        // pyro: a request that ends without an answer (its handle dropped: `window.stop()`, the sheet's
        // media, href, `disabled` or removal, a navigation, a newer generation) lets its mark go, or the
        // layout would wait for a body that never comes (a capture waits its 10 s cap): the same start
        // only, never a newer one's.
        let cancel = match (cancel, started, self.layout_bodies(page.page)) {
            (Some(cancel), Some(generation), Some(bodies)) => {
                Some(cancel.on_cancel(move || bodies.release_pending(&key, Some(generation))))
            }
            (cancel, ..) => cancel,
        };
        if let Some(mut doc) = self.doc_mut(page) {
            if let Some(entry) = doc.stylesheets.style_imports.get_mut(&node).filter(|e| e.generation == generation) {
                if let (Some(generation), Some((key, _))) = (started, mark.as_ref()) {
                    entry.marks.push((key.clone(), generation));
                }
                if let Some(slot) = entry.cancels.get_mut(index) {
                    *slot = cancel;
                }
            }
        }
    }

    /// An imported sheet of a `<style>` arrived (or failed): the layout gets
    /// its body, its own imports are fetched, and once nothing is pending
    /// the element's event is queued and what it blocked goes on.
    #[allow(clippy::too_many_arguments)]
    fn style_import_done(
        &mut self,
        page: FrameKey,
        loader: &LoaderId,
        node: NodeId,
        generation: u64,
        index: usize,
        depth: usize,
        url: &str,
        environment: &str,
        result: Result<Resource, String>,
        request_key: &str,
        // pyro: the layout body key of the request as sent (`layout_key_of`), with its mark's generation.
        layout_key: Option<(pyro_dom::layout::LayoutBodyKey, Option<u64>)>,
    ) {
        let ok = result.as_ref().is_ok_and(|r| (200..300).contains(&r.status));
        let css_ok: bool;
        {
            let Some(mut doc) = self.doc_mut(page).filter(|p| &p.main_frame.loader_id == loader) else {
                // (The document is gone or another one: the mark this request owns is let go; one it does not own,
                // a second request of the same key, is not its to touch.)
                if let (Some((key, Some(started))), Some(bodies)) = (layout_key.as_ref(), self.layout_bodies(page.page)) {
                    bodies.release_pending(key, Some(*started));
                }
                return;
            };
            let quirks = doc.main_frame.page_dom.as_ref().is_some_and(|b| b.dom.borrow().is_quirks_mode(b.document()));
            let document_url = doc.main_frame.url.clone();
            let Some(entry) = doc.stylesheets.style_imports.get_mut(&node).filter(|e| e.generation == generation)
            else {
                // (A stale import: its mark in flight is let go, for a later ask to start it again.)
                drop(doc);
                if let (Some((key, Some(started))), Some(bodies)) = (layout_key.as_ref(), self.layout_bodies(page.page)) {
                    bodies.release_pending(key, Some(*started));
                }
                return;
            };
            if let Some(cancel) = entry.cancels.get_mut(index).and_then(Option::take) {
                cancel.disarm();
            }
            entry.pending -= 1;
            // Chromium: a failed import of an imported sheet still loads a `<style>`; a link's
            // fails with any import that fails or is not CSS.
            let css = result.as_ref().is_ok_and(|r| stylesheet_mime_ok(r, quirks, &document_url));
            // A `<style>`'s own import also fails on a type that is not CSS (a text/plain sheet).
            entry.failed |= if entry.link { !ok || !css } else { (!ok || !css) && depth == 1 };
            css_ok = css;
        }
        if let Some(r) = result.as_ref().ok().filter(|r| ok && r.mime.eq_ignore_ascii_case("text/css")) {
            let (text, encoding) = pyro_dom::cssom::decode_stylesheet(&r.body, r.charset.as_deref(), &[environment]);
            // CSSOM: `CSSImportRule.styleSheet` lists the imported rules.
            if let Some(bindings) = self.doc(page).and_then(|d| d.main_frame.page_dom.clone()) {
                // pyro: under its request (URL and modifiers), at its URL after redirects.
                bindings.provide_imported_sheet(request_key, &r.url, &text, r.opaque);
            }
            // The page's layouts take this sheet rather than fetching it
            // again (they read `file:` and `data:` URLs themselves), decoded
            // (they cannot know its environment encoding).
            // (Not a modified import's: the layouts key its request apart, by its modifiers.)
            if let Some((layout_key, _)) = layout_key.filter(|_| url.starts_with("http")) {
                self.provide_layout_body(page, layout_key, pyro_dom::layout::LayoutBody {
                    image_lease: None,
                    bytes: std::sync::Arc::new(pyro_dom::cssom::stylesheet_utf8_bytes(&text)),
                    final_url: r.url.clone(),
                    opaque: r.opaque,
                    status: r.status,
                    referrer_policy: r.referrer_policy.map(|p| p.as_str().to_owned()),
                });
            }
            if depth < MAX_IMPORT_DEPTH {
                let base = url::Url::parse(&r.url).ok();
                let nested = resolve_imports(pyro_dom::cssom::leading_import_requests(&text), base.as_ref());
                for nested in nested {
                    self.fetch_style_import(page, loader, node, generation, nested, depth + 1, &r.url, r.referrer_policy, request_key, encoding);
                }
            }
        } else if let (Some((key, Some(started))), Some(bodies)) = (layout_key.filter(|_| url.starts_with("http")), self.layout_bodies(page.page)) {
            // (Only the request that owns the mark: a second request of the same key, with `started` none, would
            // have failed or released the owner's, whatever its generation, and a sheet the page accepted went
            // unrendered.)
            // pyro: a request that failed, or answered with a type the page rejected (not CSS, and no
            // quirks-mode exception), is a failure the layout's ask for it finds: it does not ask the
            // network again (Chrome makes one request). An answer of another type a quirks-mode
            // document uses is let go, for the layout to take as it always did.
            if ok && css_ok { bodies.release_pending(&key, Some(started)) } else { bodies.fail_request(&key, Some(started)) }
        }
        if self.style_imports_settled(page, loader, node) {
            // As in Chromium, the parser goes on before the event fires.
            self.stylesheets_changed(page);
        }
    }

    /// Once none of a `<style>`'s imports is pending: queues its event and
    /// stops its render blocking. True when it blocked the parser's scripts.
    fn style_imports_settled(&mut self, page: FrameKey, loader: &LoaderId, node: NodeId) -> bool {
        let (finished, bindings) = {
            let Some(mut doc) = self.doc_mut(page) else { return false };
            let bindings = doc.main_frame.page_dom.clone();
            let sheets = &mut doc.stylesheets;
            if sheets.style_imports.get(&node).is_none_or(|e| e.pending != 0) {
                return false;
            }
            (sheets.style_imports.remove(&node), bindings)
        };
        let (Some(finished), Some(bindings)) = (finished, bindings) else { return false };
        bindings.unblock_rendering(node);
        self.queue_style_event(page, loader.clone(), &bindings, node, !finished.failed);
        finished.script_blocking || finished.link
    }

    /// Fires `load` (`ok`) or `error` at a processed `<style>` in a later
    /// task, even if it is removed by then (as in Chromium). Until then it
    /// delays the document's load event.
    fn queue_style_event(&mut self, page: FrameKey, loader: LoaderId, bindings: &Rc<PageDom>, node: NodeId, ok: bool) {
        if bindings.dom.borrow_mut().add_ref(node).is_err() {
            return;
        }
        let hold = ResourceNode { dom: bindings.dom.clone(), node };
        let weak = Rc::downgrade(bindings);
        let Some(mut doc) = self.doc_mut(page) else { return };
        doc.stylesheets.style_events += 1;
        drop(doc);
        self.scheduler().post(TaskSource::DomManipulation, move |b| {
            let Some(mut doc) = b.doc_mut(page).filter(|p| p.main_frame.loader_id == loader) else { return };
            doc.stylesheets.style_events -= 1;
            drop(doc);
            if let Some(bindings) = weak.upgrade() {
                pyro_webapi::lifecycle::resource_loaded(&bindings, hold.node, ok);
            }
            // DOMContentLoaded and the load event may have waited for it.
            b.stylesheets_changed(page);
        });
    }
}

/// Whether a `<link rel=stylesheet>` response may be a style sheet (HTML "process the linked
/// resource", as browsers apply it): `text/css`; with `X-Content-Type-Options: nosniff` only
/// that. Without nosniff, a missing or unparsable Content-Type is taken as CSS, and another
/// valid type only by a quirks-mode document for a same-origin sheet.
fn stylesheet_mime_ok(r: &Resource, quirks: bool, document_url: &str) -> bool {
    let mime = r.mime.trim();
    if mime.eq_ignore_ascii_case("text/css") {
        return true;
    }
    if r.nosniff {
        return false;
    }
    let valid = mime.split_once('/').is_some_and(|(t, s)| !t.trim().is_empty() && !s.trim().is_empty());
    if !valid {
        return true;
    }
    let origin = |u: &str| url::Url::parse(u).ok().map(|u| u.origin());
    quirks && origin(&r.url).is_some_and(|o| Some(o) == origin(document_url))
}

/// pyro: `imports` with their URLs resolved against `base` (those that do not resolve dropped).
fn resolve_imports(
    imports: Vec<pyro_dom::cssom::ImportRequest>,
    base: Option<&url::Url>,
) -> Vec<pyro_dom::cssom::ImportRequest> {
    imports
        .into_iter()
        .filter_map(|mut import| {
            import.url = base?.join(&import.url).ok()?.to_string();
            Some(import)
        })
        .collect()
}
