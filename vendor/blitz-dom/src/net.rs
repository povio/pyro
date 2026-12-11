use blitz_traits::node_id::NodeId;
use selectors::context::QuirksMode;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering as Ao;
use std::{
    sync::{Arc, atomic::AtomicUsize, mpsc::Sender},
};
use style::{
    font_face::{
        FontFaceSourceFormat, FontFaceSourceFormatKeyword, FontStyleRange, Source, SourceList,
    },
    media_queries::MediaList,
    servo_arc::Arc as ServoArc,
    shared_lock::SharedRwLock,
    shared_lock::{Locked, SharedRwLockReadGuard},
    stylesheets::{
        CssRule, DocumentStyleSheet, ImportRule, Origin, Stylesheet, StylesheetInDocument,
        StylesheetLoader as ServoStylesheetLoader, UrlExtraData,
        import_rule::{ImportLayer, ImportSheet, ImportSupportsCondition},
    },
    values::{CssUrl, SourceLocation},
};

use blitz_traits::net::{AbortSignal, Bytes, NetHandler, NetProvider, Request};
use blitz_traits::shell::ShellProvider;

use url::Url;

use crate::{document::DocumentEvent, util::ImageType};

pub(crate) fn stamped_request(url: Url, signal: Option<&AbortSignal>) -> Request {
    let mut req = Request::get(url);
    if let Some(sig) = signal {
        req = req.signal(sig.clone());
    }
    req
}

/// pyro: marks `request` to be fetched in CORS mode with credentials only to the same origin
/// ("anonymous", as `shape-outside` images load): a cross-origin response the CORS check does not
/// pass is a network error. A provider that cannot make such a request must fail it.
pub fn mark_cors(request: &mut Request) {
    request.options.cors = Some(blitz_traits::net::CorsCredentials::SameOrigin);
}

/// pyro: whether `request` is to be fetched in CORS mode ([`mark_cors`], `cross-origin()`).
pub fn is_cors_request(request: &Request) -> bool {
    request.options.cors.is_some()
}

/// pyro: what a `url()`'s request URL modifiers ask of its request (CSS Values 5 § 4.5.4):
/// `cross-origin()` its mode and credentials, `integrity()` its integrity metadata,
/// `referrer-policy()` its referrer policy. The style sheet the `url()` was written in is its
/// referrer whatever the mode, as Blink sends it (`CSSImageValue::PrepareFetch`); a `url()` of the
/// document's own CSS (its referrer is `inline`, the document's URL data, by identity:
/// `DocumentUrl::inline_url_data`) leaves it to the document. Never decided by comparing URLs:
/// an external sheet at the document's URL is an external sheet.
/// pyro: each parsed style sheet's `Referrer-Policy` (its response's), by the identity of the URL
/// data it was parsed with (the object, held here, never its URL): a `url()` written in that sheet
/// names it as its referrer, which finds its policy ([`url_fetch_options`]).
///
/// pyro: an entry is an EXTERNAL sheet (inline CSS has none); its value is the response's own
/// `Referrer-Policy` (`None`: it came without one).
pub type SheetPolicies = Arc<std::sync::Mutex<std::collections::HashMap<usize, (ServoArc<Url>, Option<String>)>>>;

/// pyro: the policy of an external style sheet's own `url()` requests (background, content,
/// `@font-face`) when its response has no `Referrer-Policy`: the default, never the embedding
/// document's (the sheet's own policy container; Chrome sends such a `url()` the sheet's origin
/// across origins whatever the document's policy says). NOT the policy of the sheet's `@import`
/// requests: an import is a request of the importing sheet's client and goes under its
/// response's policy if it has one, else the document's (Chrome, measured).
const SHEET_DEFAULT_POLICY: &str = "strict-origin-when-cross-origin";

/// pyro: records the external sheet parsed with `url_data` and its response's own `policy`
/// (`None`: none). Inline CSS is recorded nowhere: its `url()`s keep the document's policy.
pub(crate) fn record_sheet_policy(policies: &SheetPolicies, url_data: &ServoArc<Url>, policy: Option<String>) {
    if let Ok(mut map) = policies.lock() {
        map.insert((&**url_data as *const Url) as usize, (url_data.clone(), policy));
    }
}

/// pyro: the record of the sheet whose URL data is `url_data` (by identity): `None` for a sheet
/// that is not a recorded external one, else its response's own policy (`Some(None)`: none).
fn sheet_policy(policies: &SheetPolicies, url_data: &ServoArc<Url>) -> Option<Option<String>> {
    let map = policies.lock().ok()?;
    map.get(&((&**url_data as *const Url) as usize))
        .filter(|(held, _)| ServoArc::ptr_eq(held, url_data))
        .map(|(_, policy)| policy.clone())
}

/// pyro: the URL data objects of a document's own CSS (inline sheets, style attributes): its
/// own `DocumentUrl` object, and that of every shared sheet it adopted as its own (a sheet parsed
/// once per thread for its text and base URL carries the first document's object). Compared by
/// identity only, never by URL.
pub type InlineUrls = Arc<std::sync::Mutex<Vec<ServoArc<Url>>>>;

/// pyro: whether `url_data` is one of `inline` (by identity).
fn is_inline(inline: &InlineUrls, url_data: &ServoArc<Url>) -> bool {
    inline.lock().is_ok_and(|own| own.iter().any(|o| ServoArc::ptr_eq(o, url_data)))
}

/// pyro: records `url_data` as one of a document's own (`InlineUrls`).
pub(crate) fn adopt_inline(inline: &InlineUrls, url_data: &ServoArc<Url>) {
    if let Ok(mut own) = inline.lock() {
        if !own.iter().any(|o| ServoArc::ptr_eq(o, url_data)) {
            own.push(url_data.clone());
        }
    }
}

/// pyro: `policies`: a `url()` without a `referrer-policy()` of its own is sent under the policy
/// of the sheet it was written in, found by that sheet object (`SheetPolicies`).
pub fn url_fetch_options(
    modifiers: Option<&style::url::RequestUrlModifiers>,
    inline: Option<&InlineUrls>,
    policies: Option<&SheetPolicies>,
) -> blitz_traits::net::FetchOptions {
    fetch_options(modifiers, inline, policies, false)
}

/// pyro: [`url_fetch_options`] for an `@import` request: under the importing sheet's own
/// response policy, else the document's (never the default that applies to the sheet's `url()`s).
pub(crate) fn import_fetch_options(
    modifiers: Option<&style::url::RequestUrlModifiers>,
    inline: Option<&InlineUrls>,
    policies: Option<&SheetPolicies>,
) -> blitz_traits::net::FetchOptions {
    fetch_options(modifiers, inline, policies, true)
}

fn fetch_options(
    modifiers: Option<&style::url::RequestUrlModifiers>,
    inline: Option<&InlineUrls>,
    policies: Option<&SheetPolicies>,
    import: bool,
) -> blitz_traits::net::FetchOptions {
    use blitz_traits::net::{CorsCredentials, FetchOptions};
    use style::url::CrossOriginModifier;
    let Some(modifiers) = modifiers else { return FetchOptions::default() };
    let cors = modifiers.cross_origin.map(|mode| match mode {
        CrossOriginModifier::Anonymous => CorsCredentials::SameOrigin,
        CrossOriginModifier::UseCredentials => CorsCredentials::Include,
    });
    FetchOptions {
        cors,
        integrity: modifiers.integrity.clone(),
        referrer_policy: modifiers.referrer_policy.map(|policy| policy.as_str().to_owned()).or_else(|| {
            let sheet = modifiers.referrer.as_ref()?;
            match sheet_policy(policies?, sheet)? {
                Some(header) => Some(header),
                None => (!import).then(|| SHEET_DEFAULT_POLICY.to_owned()),
            }
        }),
        referrer: modifiers
            .referrer
            .as_ref()
            .filter(|url| !inline.is_some_and(|inline| is_inline(inline, url)))
            .map(|url| (**url).clone()),
        client: None,
        destination: Default::default(),
        sheet: None,
    }
}

/// pyro: whether a slot's request (`stored`) is the one a `url()` with `modifiers` asks for, as
/// far as the modifiers say: a mask's or shape's own CORS mode and the frame client are not
/// theirs.
pub fn asks_same_request(
    stored: &blitz_traits::net::FetchOptions,
    modifiers: Option<&style::url::RequestUrlModifiers>,
) -> bool {
    // (The referrer is the sheet's, which an inline sheet's request leaves to the document.)
    // (A policy the `url()` does not name is its sheet's, which the stored request holds.)
    let wanted = url_fetch_options(modifiers, None, None);
    stored.integrity == wanted.integrity
        && (wanted.referrer_policy.is_none() || stored.referrer_policy == wanted.referrer_policy)
        && (wanted.cors.is_none() || stored.cors == wanted.cors)
}


/// Carries `@font-face` descriptors from CSS parsing through to font
/// registration so `parley::Collection::register_fonts` can alias the bytes
/// under the `font-family` declared in CSS rather than whatever family name
/// the TTF's own `name` table reports.
///
/// All fields are `Option` because each descriptor is independently optional
/// at the CSS level. Missing fields fall back to the values parley reads
/// from the font's own metadata.
#[derive(Clone, Debug, Default)]
pub struct FontFaceOverrides {
    /// `font-family` descriptor (the alias the rest of the stylesheet uses).
    pub family_name: Option<String>,
    /// `font-weight` descriptor as a single CSS weight (100–900). Stylo
    /// parses this as a range; we record the lower bound, which equals the
    /// upper bound in the common single-value case.
    pub weight: Option<f32>,
    /// pyro: `font-stretch` (`font-width`) descriptor in percent (a range's lower bound): faces
    /// of a family that differ in it only were all `normal` to font matching.
    pub width: Option<f32>,
    /// `font-style` descriptor mapped to fontique's `FontStyle`.
    pub style: Option<parley::fontique::FontStyle>,
    /// pyro: the slant angles the `font-style` descriptor allows a variable font's `slnt`
    /// axis: `(0, 0)` for `normal`, the range of `oblique <angle> <angle>`.
    pub slant_range: Option<(f32, f32)>,
    /// pyro: the `font-weight` descriptor's range (either order; a single weight is a range of
    /// one): font matching takes its weight nearest the one asked for, a `wght` axis is held to it.
    pub weight_range: Option<(f32, f32)>,
    /// pyro: the `font-stretch` (`font-width`) descriptor's range in percentages, as `weight_range`.
    pub width_range: Option<(f32, f32)>,
    /// pyro: the `size-adjust`, `ascent-override`, `descent-override` and `line-gap-override`
    /// descriptors, `None` when the rule has none of them.
    pub face_metrics: Option<parley::fontique::FaceMetrics>,
    /// pyro: the `font-feature-settings` and `font-variation-settings` descriptors, interned
    /// (`parley::fontique::FaceSettings::intern`), `None` when the rule has neither.
    pub face_settings: Option<u32>,
    /// `unicode-range` descriptor: the code points the face is used for.
    /// `None` (no descriptor) is every code point.
    pub unicode_range: Option<parley::fontique::UnicodeRange>,
    /// The rule's place among the `@font-face` rules of the process, rising
    /// in the order they are read: the face's precedence among the faces of a
    /// family that match a style equally. CSS checks those faces (a
    /// composite font, such as the per-subset faces of a Google Fonts family)
    /// last rule first, whichever face finished loading first.
    pub precedence: u64,
    /// pyro: owner `<style>`/`<link>` `NodeId` (`0` for non-sheet fonts).
    pub sheet_id: u64,
    /// pyro: active `@font-face` rule pointer key (`0` when not tracked by layer order).
    pub rule_key: u64,
    /// pyro: `font-display: optional` / `fallback`: a font arriving after the face's swap
    /// deadline (100 ms for `optional`, 3100 ms for `fallback`) is not swapped in
    /// (CSS Fonts 4 § 4.10, `NetHandler::block_period`).
    pub swap_deadline: Option<std::time::Duration>,
    /// Opaque shadow-host identifier for tree-scoped `@font-face` (`0` = document).
    pub shadow_scope: usize,
}

#[derive(Clone, Debug)]
pub enum Resource {
    /// pyro: the last fields are the EXIF orientation (1 to 8), optional animation frames, and pixel density `(dx, dy)`.
    Image(
        ImageType,
        u32,
        u32,
        linebender_resource_handle::Blob<u8>,
        u8,
        Option<Arc<pyro_raster::AnimatedRaster>>,
        (f32, f32),
    ),
    #[cfg(feature = "svg")]
    Svg(ImageType, crate::node::SvgImageData),
    /// The sheet, and its text when it has `@page` rules (see `BaseDocument::linked_page_css`).
    Css(DocumentStyleSheet, Option<String>),
    /// Stylesheet loaded for an `@import` rule, to be attached to the rule on the document thread
    ImportedCss(ServoArc<Locked<ImportRule>>, ServoArc<Stylesheet>),
    Font(Bytes, FontFaceOverrides),
    /// `@font-face` rule whose `src` begins with one or more `local()` candidates, resolved on
    /// the document thread against the font collection before falling back to any `url()`.
    LocalFont(Vec<FontSourceCandidate>, FontFaceOverrides),
    /// HTML fetched for an `<iframe>` element's `src`
    DocumentSrc(String),
    /// ICC color profile fetched for an `@color-profile` rule's `src`
    ColorProfile(String, Bytes),
    None,
}

pub(crate) struct ResourceHandler<T: Send + Sync + 'static> {
    doc_id: usize,
    request_id: usize,
    node_id: Option<NodeId>,
    tx: Sender<DocumentEvent>,
    shell_provider: Arc<dyn ShellProvider>,
    data: T,
}

impl<T: Send + Sync + 'static> ResourceHandler<T> {
    pub(crate) fn new(
        tx: Sender<DocumentEvent>,
        doc_id: usize,
        node_id: Option<NodeId>,
        shell_provider: Arc<dyn ShellProvider>,
        data: T,
    ) -> Self {
        static REQUEST_ID_COUNTER: AtomicUsize = AtomicUsize::new(0);
        Self {
            request_id: REQUEST_ID_COUNTER.fetch_add(1, Ao::Relaxed),
            doc_id,
            node_id,
            tx,
            shell_provider,
            data,
        }
    }

    pub(crate) fn boxed(
        tx: Sender<DocumentEvent>,
        doc_id: usize,
        node_id: Option<NodeId>,
        shell_provider: Arc<dyn ShellProvider>,
        data: T,
    ) -> Box<dyn NetHandler>
    where
        ResourceHandler<T>: NetHandler,
    {
        Box::new(Self::new(tx, doc_id, node_id, shell_provider, data)) as _
    }

    pub(crate) fn request_id(&self) -> usize {
        self.request_id
    }

    fn respond(&self, resolved_url: String, result: Result<Resource, String>) {
        let response = ResourceLoadResponse {
            request_id: self.request_id,
            node_id: self.node_id,
            resolved_url: Some(resolved_url),
            result,
        };
        let _ = self.tx.send(DocumentEvent::ResourceLoad(response));
        self.shell_provider.request_redraw();
    }
}

#[allow(unused)]
pub struct ResourceLoadResponse {
    pub request_id: usize,
    pub node_id: Option<NodeId>,
    pub resolved_url: Option<String>,
    pub result: Result<Resource, String>,
}

pub struct StylesheetHandler {
    pub source_url: Url,
    pub guard: SharedRwLock,
    pub net_provider: Arc<dyn NetProvider>,
    pub abort_signal: Option<AbortSignal>,
    /// pyro: the client of the sheet's imports (`StylesheetLoader::client`).
    pub client: Option<String>,
    /// pyro: the sheet's `Referrer-Policy` as the snapshot gave it (its link's
    /// `data-pyro-sheet-referrer-policy`), else the response's.
    pub policy: Option<String>,
    /// pyro: the document's sheet policies, which this sheet's goes into.
    pub policies: SheetPolicies,
    /// pyro: the document's quirks mode for its sheets (`BaseDocument::sheet_quirks_mode`).
    pub quirks_mode: QuirksMode,
}

impl NetHandler for ResourceHandler<StylesheetHandler> {
    fn error(self: Box<Self>, url: String, error: String) {
        self.respond(url, Err(error));
    }

    fn bytes(self: Box<Self>, resolved_url: String, bytes: Bytes) {
        self.parse_sheet(resolved_url, None, None, bytes)
    }

    fn bytes_at(self: Box<Self>, resolved_url: String, final_url: String, bytes: Bytes) {
        self.parse_sheet(resolved_url, Some(final_url), None, bytes)
    }

    fn bytes_meta(self: Box<Self>, resolved_url: String, final_url: String, _opaque: bool, policy: Option<String>, bytes: Bytes) {
        self.parse_sheet(resolved_url, Some(final_url), policy, bytes)
    }
}

impl ResourceHandler<StylesheetHandler> {
    /// pyro: `final_url`: the response's URL after redirects, which the sheet's URLs resolve
    /// against (the URL the link asked for otherwise).
    fn parse_sheet(self: Box<Self>, resolved_url: String, final_url: Option<String>, policy: Option<String>, bytes: Bytes) {
        // NOTE(Nico): I don't *think* external stylesheets should have HTML entities escaped
        // let escaped_css = html_escape::decode_html_entities(css);
        // pyro: the sheet's policy, by its URL data object (before parsing: its imports use it).
        let base = final_url.and_then(|u| Url::parse(&u).ok()).unwrap_or_else(|| self.data.source_url.clone());
        let url_data = ServoArc::new(base);
        record_sheet_policy(&self.data.policies, &url_data, self.data.policy.clone().or(policy));

        let sheet = Stylesheet::from_bytes(
            &bytes,
            UrlExtraData(url_data),
            None,
            None,
            Origin::Author,
            ServoArc::new(self.data.guard.wrap(MediaList::empty())),
            self.data.guard.clone(),
            Some(&StylesheetLoader {
                tx: self.tx.clone(),
                doc_id: self.doc_id,
                net_provider: self.data.net_provider.clone(),
                shell_provider: self.shell_provider.clone(),
                abort_signal: self.data.abort_signal.clone(),
                import_depth: 0,
                client: self.data.client.clone(),
                inline: None,
                policies: self.data.policies.clone(),
                quirks_mode: self.data.quirks_mode,
            }),
            None, // error_reporter
            self.data.quirks_mode,
        );

        self.respond(
            resolved_url,
            Ok(Resource::Css(
                DocumentStyleSheet(ServoArc::new(sheet)),
                linked_page_css(&bytes),
            )),
        );
    }
}

/// pyro: the text of a linked sheet with `@page` rules, kept for printing (the servo build
/// of Stylo parses neither `size` nor `page`).
fn linked_page_css(bytes: &[u8]) -> Option<String> {
    let css = String::from_utf8_lossy(bytes);
    css.contains("@page")
        .then(|| css.trim_start_matches('\u{feff}').to_owned())
}

/// Maximum depth of nested `@import` rules. Imports nested deeper than this
/// are refused, preventing unbounded recursion (e.g. a stylesheet whose
/// resolved `@import` URL yields another stylesheet importing in turn, with
/// the URL growing geometrically at each level).
const MAX_IMPORT_DEPTH: usize = 16;

#[derive(Clone)]
pub(crate) struct StylesheetLoader {
    pub(crate) tx: Sender<DocumentEvent>,
    pub(crate) doc_id: usize,
    pub(crate) net_provider: Arc<dyn NetProvider>,
    pub(crate) shell_provider: Arc<dyn ShellProvider>,
    pub(crate) abort_signal: Option<AbortSignal>,
    /// Depth of `@import` nesting for the stylesheet this loader is parsing
    /// (0 for a top-level stylesheet)
    pub(crate) import_depth: usize,
    /// pyro: the client of the document's requests made with other than the defaults
    /// (`BaseDocument::request_options`): `Some` in a frame's document (`""`: one without an id).
    pub(crate) client: Option<String>,
    /// pyro: the document's own URL data (`DocumentUrl::inline_url_data`) for a loader of the
    /// document's own CSS: an `@import` written there has the document as its referrer.
    pub(crate) inline: Option<InlineUrls>,
    /// pyro: the document's sheet policies (`SheetPolicies`).
    pub(crate) policies: SheetPolicies,
    /// pyro: the document's quirks mode for its sheets, imported ones too
    /// (`BaseDocument::sheet_quirks_mode`).
    pub(crate) quirks_mode: QuirksMode,
}
impl ServoStylesheetLoader for StylesheetLoader {
    fn request_stylesheet(
        &self,
        url: CssUrl,
        location: SourceLocation,
        lock: &SharedRwLock,
        media: ServoArc<Locked<MediaList>>,
        supports: Option<ImportSupportsCondition>,
        layer: ImportLayer,
        scope: Option<style::stylesheets::scope_rule::ScopeBounds>,
    ) -> ServoArc<Locked<ImportRule>> {
        if self.import_depth >= MAX_IMPORT_DEPTH || !supports.as_ref().is_none_or(|s| s.enabled) {
            return ServoArc::new(lock.wrap(ImportRule {
                url,
                stylesheet: ImportSheet::new_refused(),
                supports,
                layer,
                scope,
                source_location: location,
            }));
        }

        let import = ImportRule {
            url,
            stylesheet: ImportSheet::new_pending(),
            supports,
            layer,
            scope,
            source_location: location,
        };

        let url = import.url.url().unwrap().clone();
        // pyro: fetched as the `url()`'s request URL modifiers say (CSS Values 5 § 4.5.4).
        let mut request = stamped_request(url.as_ref().clone(), self.abort_signal.as_ref());
        // pyro: as the page sends it (its parent sheet as referrer, unless the document's own CSS),
        // so it is the same request, with the same key, as the page's own fetch of it.
        let modifiers = import.url.modifiers().map(|m| &**m);
        request.options = import_fetch_options(modifiers, self.inline.as_ref(), Some(&self.policies))
            .for_destination(blitz_traits::net::Destination::Style);
        // pyro: a frame document's import (nested ones too) is its frame's request.
        if !request.options.is_default() {
            request.options.client = self.client.clone();
        }
        let import = ServoArc::new(lock.wrap(import));
        self.net_provider.fetch(
            self.doc_id,
            request,
            ResourceHandler::boxed(
                self.tx.clone(),
                self.doc_id,
                None, // node_id
                self.shell_provider.clone(),
                NestedStylesheetHandler {
                    url: url.clone(),
                    loader: StylesheetLoader {
                        import_depth: self.import_depth + 1,
                        ..self.clone()
                    },
                    lock: lock.clone(),
                    media,
                    import_rule: import.clone(),
                    net_provider: self.net_provider.clone(),
                },
            ),
        );

        import
    }
}

struct NestedStylesheetHandler {
    loader: StylesheetLoader,
    lock: SharedRwLock,
    url: ServoArc<Url>,
    media: ServoArc<Locked<MediaList>>,
    import_rule: ServoArc<Locked<ImportRule>>,
    net_provider: Arc<dyn NetProvider>,
}

impl NetHandler for ResourceHandler<NestedStylesheetHandler> {
    fn bytes(self: Box<Self>, resolved_url: String, bytes: Bytes) {
        let base = self.data.url.clone();
        record_sheet_policy(&self.data.loader.policies, &base, None);
        self.parse_at(resolved_url, base, bytes)
    }

    /// pyro: an imported sheet's URLs (its own imports and `url()`s, and the referrer they are
    /// sent with) resolve against its URL after redirects, not the URL the `@import` named.
    fn bytes_at(self: Box<Self>, resolved_url: String, final_url: String, bytes: Bytes) {
        let base = Url::parse(&final_url).map(ServoArc::new).unwrap_or_else(|_| self.data.url.clone());
        record_sheet_policy(&self.data.loader.policies, &base, None);
        self.parse_at(resolved_url, base, bytes)
    }

    /// pyro: with its response's `Referrer-Policy`, which its own requests follow (by its URL
    /// data object: `SheetPolicies`).
    fn bytes_meta(self: Box<Self>, resolved_url: String, final_url: String, _opaque: bool, policy: Option<String>, bytes: Bytes) {
        let base = Url::parse(&final_url).map(ServoArc::new).unwrap_or_else(|_| ServoArc::new((*self.data.url).clone()));
        record_sheet_policy(&self.data.loader.policies, &base, policy);
        self.parse_at(resolved_url, base, bytes)
    }
}

impl ResourceHandler<NestedStylesheetHandler> {
    fn parse_at(self: Box<Self>, resolved_url: String, base: ServoArc<Url>, bytes: Bytes) {
        // NOTE(Nico): I don't *think* external stylesheets should have HTML entities escaped
        // let escaped_css = html_escape::decode_html_entities(css);

        let sheet = ServoArc::new(Stylesheet::from_bytes(
            &bytes,
            UrlExtraData(base),
            None,
            None,
            Origin::Author,
            self.data.media.clone(),
            self.data.lock.clone(),
            Some(&self.data.loader),
            None, // error_reporter
            self.data.loader.quirks_mode,
        ));

        // Fetch @font-face fonts
        fetch_font_face(
            self.tx.clone(),
            self.doc_id,
            self.node_id,
            &sheet,
            &self.data.net_provider,
            &self.shell_provider,
            &self.data.lock.read(),
            self.data.loader.abort_signal.as_ref(),
            None,
            None,
            &FontOrigin {
                inline: self.data.loader.inline.clone(),
                policies: self.data.loader.policies.clone(),
                client: self.data.loader.client.clone(),
                shadow_scope: 0,
            },
        );

        let import_rule = self.data.import_rule.clone();
        self.respond(resolved_url, Ok(Resource::ImportedCss(import_rule, sheet)))
    }
}

struct ColorProfileHandler {
    url: String,
}
impl NetHandler for ResourceHandler<ColorProfileHandler> {
    fn bytes(self: Box<Self>, _resolved_url: String, bytes: Bytes) {
        let url = self.data.url.clone();
        self.respond(url.clone(), Ok(Resource::ColorProfile(url, bytes)));
    }
}

struct FontFaceHandler {
    format: FontFaceSourceFormatKeyword,
    overrides: FontFaceOverrides,
}
impl NetHandler for ResourceHandler<FontFaceHandler> {
    fn block_period(&self) -> Option<std::time::Duration> {
        self.data.overrides.swap_deadline
    }
    fn bytes(mut self: Box<Self>, resolved_url: String, bytes: Bytes) {
        let result = self.data.parse(bytes);
        self.respond(resolved_url, result)
    }
}
impl FontFaceHandler {
    fn parse(&mut self, bytes: Bytes) -> Result<Resource, String> {
        if self.format == FontFaceSourceFormatKeyword::None && bytes.len() >= 4 {
            self.format = match &bytes.as_ref()[0..4] {
                // WOFF (v1) files begin with 0x774F4646 ('wOFF' in ascii)
                // See: <https://w3c.github.io/woff/woff1/spec/Overview.html#WOFFHeader>
                #[cfg(feature = "woff")]
                b"wOFF" => FontFaceSourceFormatKeyword::Woff,
                // WOFF2 files begin with 0x774F4632 ('wOF2' in ascii)
                // See: <https://w3c.github.io/woff/woff2/#woff20Header>
                #[cfg(feature = "woff")]
                b"wOF2" => FontFaceSourceFormatKeyword::Woff2,
                // Opentype fonts with CFF data begin with 0x4F54544F ('OTTO' in ascii)
                // See: <https://learn.microsoft.com/en-us/typography/opentype/spec/otff#organization-of-an-opentype-font>
                b"OTTO" => FontFaceSourceFormatKeyword::Opentype,
                // Opentype fonts truetype outlines begin with 0x00010000
                // See: <https://learn.microsoft.com/en-us/typography/opentype/spec/otff#organization-of-an-opentype-font>
                &[0x00, 0x01, 0x00, 0x00] => FontFaceSourceFormatKeyword::Truetype,
                // Truetype fonts begin with 0x74727565 ('true' in ascii)
                // See: <https://developer.apple.com/fonts/TrueType-Reference-Manual/RM06/Chap6.html#ScalerTypeNote>
                b"true" => FontFaceSourceFormatKeyword::Truetype,
                _ => FontFaceSourceFormatKeyword::None,
            }
        }

        // Satisfy rustc's mutability linting with woff feature both enabled/disabled
        #[cfg(feature = "woff")]
        let mut bytes = bytes;

        match self.format {
            #[cfg(feature = "woff")]
            FontFaceSourceFormatKeyword::Woff => {
                #[cfg(feature = "tracing")]
                tracing::info!("Decompressing woff1 font");

                // Use wuff crate to decompress font
                let decompressed = wuff::decompress_woff1(&bytes).ok();

                if let Some(decompressed) = decompressed {
                    bytes = Bytes::from(decompressed);
                } else {
                    #[cfg(feature = "tracing")]
                    tracing::warn!("Failed to decompress woff1 font");
                }
            }
            #[cfg(feature = "woff")]
            FontFaceSourceFormatKeyword::Woff2 => {
                #[cfg(feature = "tracing")]
                tracing::info!("Decompressing woff2 font");

                // Use wuff crate to decompress font
                let decompressed = wuff::decompress_woff2(&bytes).ok();

                if let Some(decompressed) = decompressed {
                    bytes = Bytes::from(decompressed);
                } else {
                    #[cfg(feature = "tracing")]
                    tracing::warn!("Failed to decompress woff2 font");
                }
            }
            FontFaceSourceFormatKeyword::None => {
                // Should this be an error?
                return Ok(Resource::None);
            }
            _ => {}
        }

        Ok(Resource::Font(bytes, std::mem::take(&mut self.overrides)))
    }
}

/// Fetch the fonts of all `@font-face` rules in `sheet`
#[allow(clippy::too_many_arguments)]
pub(crate) fn fetch_font_face(
    tx: Sender<DocumentEvent>,
    doc_id: usize,
    node_id: Option<NodeId>,
    sheet: &Stylesheet,
    network_provider: &Arc<dyn NetProvider>,
    shell_provider: &Arc<dyn ShellProvider>,
    read_guard: &SharedRwLockReadGuard,
    abort_signal: Option<&AbortSignal>,
    device: Option<&style::device::Device>,
    pending: Option<&mut Vec<PendingFont>>,
    origin: &FontOrigin,
) {
    fetch_font_face_rules(
        sheet.contents(read_guard).rules(read_guard).iter(),
        tx,
        doc_id,
        node_id,
        network_provider,
        shell_provider,
        read_guard,
        abort_signal,
        device,
        pending,
        origin,
    )
}

/// pyro: what a font request needs to know of where its `@font-face` was written: the font is
/// requested with the style sheet that holds the rule as referrer, under that sheet's
/// `Referrer-Policy` (CSS Values 5 § 4.5.4; Blink `FontResource` takes the sheet's referrer like
/// any `url()`), and as its document's frame's request in a frame.
#[derive(Clone)]
pub(crate) struct FontOrigin {
    /// The document's own CSS (`StylesheetLoader::inline`): its `url()`s leave the referrer to the document.
    pub(crate) inline: Option<InlineUrls>,
    /// The document's sheet policies (`SheetPolicies`).
    pub(crate) policies: SheetPolicies,
    /// The client of a frame document's requests (`BaseDocument::request_client`).
    pub(crate) client: Option<String>,
    /// Opaque shadow-host identifier (`0` = document).
    pub(crate) shadow_scope: usize,
}

impl FontOrigin {
    /// How a `src` `url()` with `modifiers` is requested.
    fn options(&self, modifiers: Option<&style::url::RequestUrlModifiers>) -> blitz_traits::net::FetchOptions {
        let mut options = url_fetch_options(modifiers, self.inline.as_ref(), Some(&self.policies));
        if !options.is_default() {
            options.client = self.client.clone();
        }
        options
    }
}

/// pyro: a face of an `@font-face` rule with a `unicode-range`, whose fetch waits until some text of
/// the document has a code point in the range (CSS Fonts 4 § 4.5: "the user agent must not download
/// or use the font for code points outside this set"; Chromium starts a face's load when text needs it).
/// [`BaseDocument::start_pending_fonts`](crate::BaseDocument) starts it.
pub(crate) struct PendingFont {
    url: Url,
    /// How it is requested (`FontOrigin::options`).
    options: blitz_traits::net::FetchOptions,
    format: FontFaceSourceFormatKeyword,
    pub(crate) overrides: FontFaceOverrides,
    pub(crate) node_id: Option<NodeId>,
}

#[derive(Clone, Debug)]
pub enum FontSourceCandidate {
    Local(String),
    Url {
        url: Url,
        options: blitz_traits::net::FetchOptions,
        format: FontFaceSourceFormatKeyword,
    },
}

impl PendingFont {
    pub(crate) fn new(
        url: Url,
        options: blitz_traits::net::FetchOptions,
        format: FontFaceSourceFormatKeyword,
        overrides: FontFaceOverrides,
        node_id: Option<NodeId>,
    ) -> Self {
        Self { url, options, format, overrides, node_id }
    }

    /// Whether one of `code_points` is in the face's `unicode-range`.
    pub(crate) fn needed_by(&self, code_points: &[u32]) -> bool {
        self.overrides.unicode_range.as_ref().is_none_or(|range| code_points.iter().any(|c| range.contains(*c)))
    }

    /// Starts the face's fetch.
    pub(crate) fn fetch(
        self,
        tx: Sender<DocumentEvent>,
        doc_id: usize,
        network_provider: &Arc<dyn NetProvider>,
        shell_provider: &Arc<dyn ShellProvider>,
        abort_signal: Option<&AbortSignal>,
    ) {
        fetch_font(self.url, self.options, self.format, self.overrides, tx, doc_id, self.node_id, network_provider, shell_provider, abort_signal);
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn fetch_font(
    url: Url,
    options: blitz_traits::net::FetchOptions,
    format: FontFaceSourceFormatKeyword,
    overrides: FontFaceOverrides,
    tx: Sender<DocumentEvent>,
    doc_id: usize,
    node_id: Option<NodeId>,
    network_provider: &Arc<dyn NetProvider>,
    shell_provider: &Arc<dyn ShellProvider>,
    abort_signal: Option<&AbortSignal>,
) {
    let mut request = stamped_request(url, abort_signal);
    request.options = options.for_destination(blitz_traits::net::Destination::Font);
    network_provider.fetch(
        doc_id,
        request,
        ResourceHandler::boxed(tx, doc_id, node_id, shell_provider.clone(), FontFaceHandler { format, overrides }),
    );
}

/// Fetch the fonts of the `@font-face` rules among `rules`
#[allow(clippy::too_many_arguments)]
pub(crate) fn fetch_font_face_rules<'a>(
    rules: impl Iterator<Item = &'a CssRule>,
    tx: Sender<DocumentEvent>,
    doc_id: usize,
    node_id: Option<NodeId>,
    network_provider: &Arc<dyn NetProvider>,
    shell_provider: &Arc<dyn ShellProvider>,
    read_guard: &'a SharedRwLockReadGuard,
    abort_signal: Option<&AbortSignal>,
    device: Option<&style::device::Device>,
    mut pending: Option<&mut Vec<PendingFont>>,
    origin: &FontOrigin,
) {
    // pyro: `@font-face` rules nested in conditional group rules (`@media`, `@supports`) and
    // `@layer` blocks count too (css-conditional at-media-content-002 / at-supports-content-002).
    // A `@supports` block whose condition fails is skipped, and so is a `@media` block whose
    // list does not match the device (when there is one: imported sheets load without it).
    fn flatten<'a>(
        rules: impl Iterator<Item = &'a CssRule>,
        guard: &'a SharedRwLockReadGuard,
        device: Option<&style::device::Device>,
        out: &mut Vec<&'a CssRule>,
    ) {
        for rule in rules {
            match rule {
                CssRule::Media(media) => {
                    let matches = device.is_none_or(|device| {
                        media.media_queries.read_with(guard).evaluate(
                            device,
                            QuirksMode::NoQuirks,
                            &mut style::stylesheets::CustomMediaEvaluator::none(),
                        )
                    });
                    if matches {
                        flatten(media.rules.read_with(guard).0.iter(), guard, device, out)
                    }
                }
                CssRule::Supports(supports) if supports.enabled => {
                    flatten(supports.rules.read_with(guard).0.iter(), guard, device, out)
                }
                CssRule::LayerBlock(layer) => flatten(layer.rules.read_with(guard).0.iter(), guard, device, out),
                CssRule::Navigation(nav) => flatten(nav.rules.read_with(guard).0.iter(), guard, device, out),
                // pyro: `@font-face` defines a name globally wherever it is nested, in `@starting-style` too
                // (css-transitions-2 § 3.2; WPT css-transitions starting-style-name-defining-rules).
                CssRule::StartingStyle(starting) => flatten(starting.rules.read_with(guard).0.iter(), guard, device, out),
                _ => out.push(rule),
            }
        }
    }
    let mut flat = Vec::new();
    flatten(rules, read_guard, device, &mut flat);
    for rule in &flat {
        if let CssRule::ColorProfile(profile) = rule
            && let Some(url) = profile.src.as_ref().and_then(|s| s.url())
        {
            let resolved = (**url).clone();
            let mut request = stamped_request(resolved.clone(), abort_signal);
            request.options = blitz_traits::net::FetchOptions::default()
                .for_destination(blitz_traits::net::Destination::Image);
            network_provider.fetch(
                doc_id,
                request,
                ResourceHandler::boxed(
                    tx.clone(),
                    doc_id,
                    node_id,
                    shell_provider.clone(),
                    ColorProfileHandler { url: resolved.to_string() },
                ),
            );
        }
    }
    flat.into_iter()
        .filter_map(|rule| match rule {
            CssRule::FontFace(font_face) => {
                let descriptor = &font_face.read_with(read_guard).descriptors;
                let family = descriptor.font_family.as_ref()?;
                let src = descriptor.src.as_ref()?;
                // Capture the @font-face descriptors so parley can register
                // the font under the CSS-declared family name (and weight /
                // style) rather than whatever metadata the TTF reports.
                // Rules are read in order within a sheet; sheets in the order they load.
                static RULE_ORDER: AtomicU64 = AtomicU64::new(1);
                let weight = descriptor.font_weight.as_ref().and_then(|range| range.explicit());
                let width = descriptor.font_width.as_ref().and_then(|range| range.explicit());
                let style = descriptor.font_style.as_ref().and_then(|range| range.explicit());
                let overrides = FontFaceOverrides {
                    family_name: Some(family.name.to_string()),
                    // pyro: a reversed range (`900 100`) is the same range.
                    weight: weight.and_then(|range| {
                        let (a, b) = (range.0.compute()?.value(), range.1.compute()?.value());
                        Some(a.min(b))
                    }),
                    weight_range: weight
                        .and_then(|range| Some((range.0.compute()?.value(), range.1.compute()?.value()))),
                    width_range: width
                        .and_then(|range| range.compute())
                        .map(|range| (range.0.0.to_float(), range.1.0.to_float())),
                    width: width
                        .and_then(|range| range.compute())
                        .map(|range| range.0.0.to_float().min(range.1.0.to_float())),
                    style: style.map(stylo_to_fontique_style),
                    slant_range: style.and_then(|style| match style {
                        FontStyleRange::Italic => None,
                        FontStyleRange::Oblique(min, max) => {
                            Some((descriptor_angle(min).unwrap_or(0.0), descriptor_angle(max).unwrap_or(0.0)))
                        }
                    }),
                    unicode_range: descriptor.unicode_range.as_deref().map(unicode_range),
                    precedence: RULE_ORDER.fetch_add(1, Ao::Relaxed),
                    sheet_id: node_id.map_or(0, |id| id.as_u64()),
                    rule_key: font_face.raw_ptr().as_ptr() as u64,
                    swap_deadline: match descriptor.font_display {
                        Some(style::font_face::FontDisplay::Optional) => {
                            Some(std::time::Duration::from_millis(100))
                        }
                        Some(style::font_face::FontDisplay::Fallback) => {
                            Some(std::time::Duration::from_millis(3100))
                        }
                        _ => None,
                    },
                    face_metrics: {
                        // `normal` (no override) computes to -1.
                        let metric = |value: &Option<style::values::specified::font::MetricsOverride>| {
                            value.as_ref().and_then(|value| value.compute()).map(|p| p.0).filter(|v| *v >= 0.0)
                        };
                        let face = parley::fontique::FaceMetrics {
                            size_adjust: descriptor
                                .size_adjust
                                .as_ref()
                                .and_then(|value| value.compute())
                                .map(|p| p.0)
                                .filter(|v| *v >= 0.0 && *v != 1.0),
                            ascent: metric(&descriptor.ascent_override),
                            descent: metric(&descriptor.descent_override),
                            line_gap: metric(&descriptor.line_gap_override),
                        };
                        (face != parley::fontique::FaceMetrics::default()).then_some(face)
                    },
                    face_settings: {
                        let features = descriptor.font_feature_settings.as_ref().map_or(Vec::new(), |settings| {
                            settings
                                .0
                                .iter()
                                .filter_map(|f| Some((f.tag.0.to_be_bytes(), u16::try_from(f.value.resolve()?).ok()?)))
                                .collect()
                        });
                        let variations = descriptor.font_variation_settings.as_ref().map_or(Vec::new(), |settings| {
                            settings.0.iter().filter_map(|v| Some((v.tag.0.to_be_bytes(), v.value.resolve()?))).collect()
                        });
                        let id = parley::fontique::FaceSettings { features, variations }.intern();
                        (id != 0).then_some(id)
                    },
                    shadow_scope: origin.shadow_scope,
                };
                Some((src, overrides))
            }
            _ => None,
        })
        .for_each(|(source_list, overrides)| {
            let candidates = font_source_candidates(source_list, origin);
            let Some(first) = candidates.first() else {
                return;
            };
            match first {
                FontSourceCandidate::Local(_) => {
                    let response = ResourceLoadResponse {
                        request_id: 0,
                        node_id,
                        resolved_url: None,
                        result: Ok(Resource::LocalFont(candidates, overrides)),
                    };
                    let _ = tx.send(DocumentEvent::ResourceLoad(response));
                    shell_provider.request_redraw();
                }
                FontSourceCandidate::Url { url, options, format } => {
                    // pyro: a face of a `unicode-range` is fetched once text needs it, where the caller
                    // keeps the pending faces (`BaseDocument::start_pending_fonts`); else at once.
                    if overrides.unicode_range.is_some() {
                        if let Some(pending) = pending.as_mut() {
                            pending.push(PendingFont {
                                url: url.clone(),
                                options: options.clone(),
                                format: *format,
                                overrides,
                                node_id,
                            });
                            return;
                        }
                    }
                    fetch_font(
                        url.clone(),
                        options.clone(),
                        *format,
                        overrides,
                        tx.clone(),
                        doc_id,
                        node_id,
                        network_provider,
                        shell_provider,
                        abort_signal,
                    );
                }
            }
        })
}

/// The code points of an `@font-face` `unicode-range` descriptor.
fn unicode_range(ranges: &[cssparser::UnicodeRange]) -> parley::fontique::UnicodeRange {
    parley::fontique::UnicodeRange::new(ranges.iter().map(|range| range.start..=range.end))
}

/// Ordered `local()` and supported `url()` candidates from an `@font-face` `src` list, stopping at
/// the first supported `url()` since a valid `url()` is always the last source that can be tried.
fn font_source_candidates(source_list: &SourceList, origin: &FontOrigin) -> Vec<FontSourceCandidate> {
    let mut out = Vec::new();
    for source in &source_list.0 {
        match source {
            Source::Local(family) => {
                out.push(FontSourceCandidate::Local(family.name.to_string()));
            }
            Source::Url(url_source) => {
                let Some(url) = url_source.url.url() else {
                    #[cfg(feature = "tracing")]
                    tracing::warn!("Skipping @font-face source with unresolvable url");
                    continue;
                };

                // pyro: a `tech()` source needing a technology we do not render is skipped.
                if !style::font_face::FontFaceSourceTechFlags::SERVO_SUPPORTED.contains(url_source.tech_flags) {
                    continue;
                }

                let format = match &url_source.format_hint {
                    Some(FontFaceSourceFormat::Keyword(keyword)) => *keyword,
                    Some(FontFaceSourceFormat::String(string)) => font_format_from_string(string),
                    None => font_format_from_extension(url),
                };

                let supported = match format {
                    FontFaceSourceFormatKeyword::None
                    | FontFaceSourceFormatKeyword::Collection
                    | FontFaceSourceFormatKeyword::Opentype
                    | FontFaceSourceFormatKeyword::Truetype => true,
                    FontFaceSourceFormatKeyword::Woff | FontFaceSourceFormatKeyword::Woff2 => {
                        cfg!(feature = "woff")
                    }
                    FontFaceSourceFormatKeyword::EmbeddedOpentype
                    | FontFaceSourceFormatKeyword::Svg
                    | FontFaceSourceFormatKeyword::Unknown => false,
                };
                if !supported {
                    #[cfg(feature = "tracing")]
                    tracing::warn!("Skipping unsupported font of type {:?}", format);
                    continue;
                }

                out.push(FontSourceCandidate::Url {
                    url: url.as_ref().clone(),
                    options: origin.options(url_source.url.modifiers().map(|v| &**v)),
                    format,
                });
                break;
            }
        }
    }
    out
}

/// Map a `format("...")` string hint to a format. Besides the keywords, this
/// accepts the legacy `-variations` strings and the `ttf`/`otf` extensions.
fn font_format_from_string(format: &str) -> FontFaceSourceFormatKeyword {
    const FORMATS: &[(&str, FontFaceSourceFormatKeyword)] = &[
        ("collection", FontFaceSourceFormatKeyword::Collection),
        (
            "embedded-opentype",
            FontFaceSourceFormatKeyword::EmbeddedOpentype,
        ),
        ("opentype", FontFaceSourceFormatKeyword::Opentype),
        ("opentype-variations", FontFaceSourceFormatKeyword::Opentype),
        ("otf", FontFaceSourceFormatKeyword::Opentype),
        ("svg", FontFaceSourceFormatKeyword::Svg),
        ("truetype", FontFaceSourceFormatKeyword::Truetype),
        ("truetype-variations", FontFaceSourceFormatKeyword::Truetype),
        ("ttf", FontFaceSourceFormatKeyword::Truetype),
        ("woff", FontFaceSourceFormatKeyword::Woff),
        ("woff-variations", FontFaceSourceFormatKeyword::Woff),
        ("woff2", FontFaceSourceFormatKeyword::Woff2),
        ("woff2-variations", FontFaceSourceFormatKeyword::Woff2),
    ];
    FORMATS
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(format))
        .map_or(FontFaceSourceFormatKeyword::Unknown, |(_, format)| *format)
}

/// Guess a font's format from the file extension of its url's path. Urls
/// with no known extension, such as `data:` urls, get
/// `FontFaceSourceFormatKeyword::None` and are sniffed from their bytes once
/// fetched.
fn font_format_from_extension(url: &Url) -> FontFaceSourceFormatKeyword {
    const EXTENSIONS: &[(&str, FontFaceSourceFormatKeyword)] = &[
        ("eot", FontFaceSourceFormatKeyword::EmbeddedOpentype),
        ("otf", FontFaceSourceFormatKeyword::Opentype),
        ("svg", FontFaceSourceFormatKeyword::Svg),
        ("ttc", FontFaceSourceFormatKeyword::Collection),
        ("ttf", FontFaceSourceFormatKeyword::Truetype),
        ("woff", FontFaceSourceFormatKeyword::Woff),
        ("woff2", FontFaceSourceFormatKeyword::Woff2),
    ];
    if url.cannot_be_a_base() {
        return FontFaceSourceFormatKeyword::None;
    }
    let file_name = url.path().rsplit('/').next().unwrap_or_default();
    let Some((_, extension)) = file_name.rsplit_once('.') else {
        return FontFaceSourceFormatKeyword::None;
    };
    EXTENSIONS
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(extension))
        .map_or(FontFaceSourceFormatKeyword::None, |(_, format)| *format)
}

/// pyro: the degrees of an angle of a `font-style` descriptor for font matching: an explicit `oblique 14deg`
/// is stored one fixed-point step above the keyword so the two serialize apart (`SpecifiedFontStyle::parse`),
/// but is 14deg for matching (CSS Fonts 4 § 5.2).
pub(crate) fn descriptor_angle(angle: &style::values::specified::Angle) -> Option<f32> {
    angle.degrees().map(|degrees| {
        if degrees == style::values::computed::font::FontStyle::EXPLICIT_DEFAULT_OBLIQUE_DEGREES {
            style::values::computed::font::FontStyle::DEFAULT_OBLIQUE_DEGREES as f32
        } else {
            degrees
        }
    })
}

/// Translate stylo's `@font-face` `font-style` descriptor into the fontique
/// `FontStyle` enum used by parley. Stylo encodes Italic and Oblique-with-
/// angle distinctly; CSS's bare `normal` is parsed as `Oblique(0deg, 0deg)`
/// by stylo (see the `FontStyle::parse` impl in stylo's `font_face.rs`), so
/// that pattern is treated as `Normal` here.
fn stylo_to_fontique_style(style: &FontStyleRange) -> parley::fontique::FontStyle {
    use parley::fontique::FontStyle as Fq;
    match style {
        FontStyleRange::Italic => Fq::Italic,
        FontStyleRange::Oblique(min, max) => {
            let angle = descriptor_angle(min);
            // Stylo emits `Oblique(0deg, 0deg)` for the literal CSS `normal`
            // keyword. Map that back to `Normal` so parley's font matching
            // doesn't misclassify upright fonts.
            // pyro: a range that has 0deg in it (`oblique 0deg 15deg`, a variable font's `slnt`
            // axis) is an upright face that can slant (`FontFaceOverrides::slant_range`).
            let (low, high) = (angle.unwrap_or(0.0), descriptor_angle(max).unwrap_or(0.0));
            if low.min(high) <= 0.0 && low.max(high) >= 0.0 {
                Fq::Normal
            } else {
                Fq::Oblique(angle)
            }
        }
    }
}

/// Handles HTML fetched for an `<iframe>` element's `src`
pub(crate) struct DocumentSrcHandler;

impl NetHandler for ResourceHandler<DocumentSrcHandler> {
    fn bytes(self: Box<Self>, resolved_url: String, bytes: Bytes) {
        let html = String::from_utf8_lossy(&bytes).into_owned();
        self.respond(resolved_url, Ok(Resource::DocumentSrc(html)));
    }
}

pub struct ImageHandler {
    kind: ImageType,
    budget: pyro_raster::PageRasters,
    /// pyro: what the request was made with ([`mark_cors`], [`url_fetch_options`]): an image
    /// fetched with other than the defaults answers under its [`FetchOptions::cache_key`].
    ///
    /// [`FetchOptions::cache_key`]: blitz_traits::net::FetchOptions::cache_key
    options: blitz_traits::net::FetchOptions,
    /// pyro: the URL of the document the image is for: a response from another origin fetched
    /// without CORS is opaque, and shown as its EXIF orientation says whatever
    /// `image-orientation` says (CSS Images 3 § 5.1).
    document: Option<Url>,
    /// pyro: the pixels decoded ahead of the response's delivery ([`NetHandler::prepare`]).
    prepared: Option<Arc<std::sync::Mutex<Option<pyro_raster::Prepared>>>>,
}
impl ImageHandler {
    pub fn new(kind: ImageType, budget: &pyro_raster::PageRasters) -> Self {
        Self { kind, budget: budget.clone(), options: Default::default(), document: None, prepared: None }
    }

    /// pyro: the image is for the document at `url` ([`Self::document`]).
    pub fn document(mut self, url: &Url) -> Self {
        self.document = Some(url.clone());
        self
    }

    /// pyro: fetched in CORS mode ([`mark_cors`]) when `cors` is.
    pub fn cors(mut self, cors: bool) -> Self {
        self.options.cors = cors.then_some(blitz_traits::net::CorsCredentials::SameOrigin);
        self
    }

    /// pyro: fetched with `options` (a `url()`'s request URL modifiers).
    pub fn options(mut self, options: blitz_traits::net::FetchOptions) -> Self {
        self.options = options;
        self
    }
}

impl NetHandler for ResourceHandler<ImageHandler> {
    fn error(self: Box<Self>, resolved_url: String, error: String) {
        let key = self.data.options.cache_key(&resolved_url);
        self.respond(key, Err(error));
    }

    fn bytes(self: Box<Self>, resolved_url: String, bytes: Bytes) {
        self.bytes_from(resolved_url.clone(), resolved_url, false, bytes)
    }

    /// pyro: a raster image's decode, with its pixels reserved here (in delivery order): a page
    /// of photos decodes them on several threads.
    fn prepare(&mut self, bytes: &Bytes) -> Option<Box<dyn FnOnce() + Send>> {
        let admitted = self.data.budget.admit(bytes)?;
        let slot = Arc::new(std::sync::Mutex::new(None));
        self.data.prepared = Some(slot.clone());
        let bytes = bytes.clone();
        Some(Box::new(move || {
            let prepared = admitted.decode(&bytes);
            *slot.lock().unwrap_or_else(|err| err.into_inner()) = Some(prepared);
        }))
    }

    /// pyro: the response's tainting, as the network saw it, decides an opaque image (a no-cors
    /// redirect chain through another origin is opaque though it ends at the document's); the
    /// final URL's origin decides for a provider that does not report it.
    fn bytes_from(self: Box<Self>, resolved_url: String, final_url: String, tainted: bool, bytes: Bytes) {
        self.bytes_meta_dpr(resolved_url, final_url, tainted, None, None, bytes)
    }

    fn bytes_meta_dpr(
        self: Box<Self>,
        resolved_url: String,
        final_url: String,
        tainted: bool,
        _referrer_policy: Option<String>,
        content_dpr: Option<f32>,
        bytes: Bytes,
    ) {
        let mut result = self.data.parse(&resolved_url, bytes);
        if let Some(dpr) = content_dpr.filter(|d| d.is_finite() && *d > 0.0) {
            match &mut result {
                Ok(Resource::Image(_, _, _, _, _, _, density)) => {
                    *density = (density.0 * dpr, density.1 * dpr);
                }
                #[cfg(feature = "svg")]
                Ok(Resource::Svg(_, svg)) => {
                    svg.density = dpr;
                }
                _ => {}
            }
        }
        // pyro: an opaque response's pixels stay as its EXIF orientation turned them: as
        // orientation 1, which `image-orientation: none` has nothing to undo of.
        // pyro: the tainting the provider reports with the response (the stored value's) decides
        // the orientation, never inferred from the final URL.
        let opaque = self.data.options.cors.is_none() && tainted;
        if opaque {
            if let Ok(Resource::Image(_, _, _, _, orientation, _, _)) = &mut result {
                *orientation = 1;
            }
        }
        // pyro: HTML-in-Canvas privacy: an opaque response is noted with its pixels; so is one,
        // fetched without CORS, whose final URL is of another origin than its request's (for a
        // provider that reports no tainting).
        let redirected = self.data.options.cors.is_none()
            && match (Url::parse(&resolved_url), Url::parse(&final_url)) {
                (Ok(request), Ok(response)) => request.origin() != response.origin(),
                _ => false,
            };
        if opaque || redirected {
            match &result {
                Ok(Resource::Image(_, _, _, pixels, _, _, _)) => {
                    let weak = pixels.downgrade();
                    note_opaque_image(image_key(pixels), Box::new(move || weak.upgrade().is_some()));
                }
                #[cfg(feature = "svg")]
                Ok(Resource::Svg(_, svg)) => {
                    let weak = std::sync::Arc::downgrade(&svg.tree);
                    note_opaque_image(svg_image_key(svg), Box::new(move || weak.strong_count() > 0));
                }
                _ => {}
            }
        }
        // pyro: an image fetched with CORS (or other options) answers under its key.
        let key = self.data.options.cache_key(&resolved_url);
        self.respond(key, result)
    }
}

pub use pyro_raster::decode_jpeg;

/// pyro: the images whose response was opaque (a no-cors response tainted by another origin, a
/// redirect through one included), by [`image_key`]/[`svg_image_key`]: HTML-in-Canvas privacy
/// (blitz-paint `Privacy`) leaves them out of what a page can read back from a canvas.
///
/// Bounded by what is alive: each key is kept with a weak handle to its image and forgotten once
/// the image is dropped (swept when the set doubles), never while the image lives, so an opaque
/// image cannot read as clean because the set filled up. (A weak handle also keeps an SVG tree's
/// address from being reused by another image while its key is here.)
static OPAQUE_IMAGES: std::sync::LazyLock<std::sync::Mutex<OpaqueImages>> = std::sync::LazyLock::new(Default::default);

type Alive = Box<dyn Fn() -> bool + Send>;

struct OpaqueImages {
    keys: std::collections::HashMap<u64, Alive>,
    /// The size at which the next sweep of dropped images runs.
    sweep_at: usize,
}

impl Default for OpaqueImages {
    fn default() -> Self {
        Self { keys: Default::default(), sweep_at: OPAQUE_SWEEP_MIN }
    }
}

const OPAQUE_SWEEP_MIN: usize = 1024;

/// pyro: the key of a decoded raster image's pixels (its `Blob` id, kept by every clone).
pub fn image_key(pixels: &linebender_resource_handle::Blob<u8>) -> u64 {
    pixels.id()
}

/// pyro: the key of a parsed SVG image (its tree's address while it lives; a later image at a
/// reused address only reads as opaque, and is left out).
#[cfg(feature = "svg")]
pub fn svg_image_key(svg: &crate::node::SvgImageData) -> u64 {
    std::sync::Arc::as_ptr(&svg.tree) as usize as u64
}

/// pyro: whether the image with `key` came from an opaque response ([`OPAQUE_IMAGES`]).
pub fn is_opaque_image(key: u64) -> bool {
    OPAQUE_IMAGES.lock().is_ok_and(|set| set.keys.contains_key(&key))
}

/// Notes the image with `key` as opaque while `alive` says it lives.
fn note_opaque_image(key: u64, alive: Alive) {
    if let Ok(mut set) = OPAQUE_IMAGES.lock() {
        set.keys.insert(key, alive);
        if set.keys.len() >= set.sweep_at {
            set.keys.retain(|_, alive| alive());
            set.sweep_at = OPAQUE_SWEEP_MIN.max(set.keys.len() * 2);
        }
    }
}

impl ImageHandler {
    fn parse(&self, url: &str, bytes: Bytes) -> Result<Resource, String> {
        let prepared = self.prepared.as_ref().and_then(|slot| slot.lock().unwrap_or_else(|err| err.into_inner()).take());
        let image_err = match self.budget.decode_prepared(&bytes, prepared) {
            Ok(image) => return Ok(Resource::Image(self.kind, image.width, image.height, image.blob, image.orientation, image.animation, image.density)),
            Err(error) => error.to_string(),
        };

        #[cfg(feature = "svg")]
        let svg_err = {
            let parse = |data: &[u8]| crate::util::parse_svg_resources(data, None, &self.budget);
            match parse(&bytes) {
                // pyro: its `<view>` fragment, and its source when it has no size. The source is
                // also kept for inline SVG that masks with it (`svg_css`), up to a size: an image of
                // any kind can be a mask image (the cache is by URL), and most never are; a larger
                // one leaves the SVG element it masks unmasked.
                Ok(svg) => {
                    let mut svg = svg.for_url(&bytes, url);
                    const MAX_KEPT_SOURCE: usize = 256 << 10;
                    if svg.source.is_none() && bytes.len() <= MAX_KEPT_SOURCE {
                        svg.source = crate::util::SvgSource::copy(&bytes, &self.budget);
                    }
                    // pyro: one with a `<foreignObject>` is drawn as a document of its own
                    // (`BaseDocument::svg_image_documents`).
                    if bytes.len() <= MAX_KEPT_SOURCE
                        && memchr_foreign_object(&bytes)
                        && let Ok(text) = std::str::from_utf8(&bytes)
                    {
                        svg.foreign_source = crate::util::SvgSource::copy(text, &self.budget);
                    }
                    return Ok(Resource::Svg(self.kind, svg));
                }
                // pyro: a document loaded for an element of it that a `clip-path`, `filter` or
                // `mask` references need not be an image usvg accepts (a root of no size,
                // `<svg width="0" height="0">`, is common): it is kept for its source.
                Err(e) => {
                    if let (ImageType::Reference(_), true) = (self.kind, bytes.len() <= 256 << 10) {
                        let sized = crate::node::embeddable_svg(&bytes);
                        if let Some(mut svg) = sized.and_then(|sized| parse(sized.as_bytes()).ok()) {
                            svg.source = crate::util::SvgSource::copy(&bytes, &self.budget);
                            return Ok(Resource::Svg(self.kind, svg));
                        }
                    }
                    e.to_string()
                }
            }
        };
        #[cfg(not(feature = "svg"))]
        let svg_err = {
            let _ = url;
            "svg feature disabled"
        };

        Err(format!(
            "Could not parse image ({} bytes): image-crate error: {image_err}; svg fallback error: {svg_err}",
            bytes.len()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use parley::fontique::FontStyle as Fq;
    use style::stylesheets::AllowImportRules;
    use style::values::specified::Angle;

    fn oblique(min_deg: f32, max_deg: f32) -> FontStyleRange {
        FontStyleRange::Oblique(Angle::from_degrees(min_deg), Angle::from_degrees(max_deg))
    }

    /// The `unicode-range` of each `@font-face` rule in `css`
    fn unicode_ranges(css: &str) -> Vec<Option<parley::fontique::UnicodeRange>> {
        let lock = SharedRwLock::new();
        let base_url = Url::parse("https://example.com/css/style.css").unwrap();
        let sheet = Stylesheet::from_str(
            css,
            UrlExtraData(ServoArc::new(base_url)),
            Origin::Author,
            ServoArc::new(lock.wrap(MediaList::empty())),
            lock.clone(),
            None,
            None,
            QuirksMode::NoQuirks,
            AllowImportRules::No,
        );
        let guard = lock.read();
        sheet
            .contents(&guard)
            .rules(&guard)
            .iter()
            .filter_map(|rule| match rule {
                CssRule::FontFace(font_face) => Some(
                    font_face
                        .read_with(&guard)
                        .descriptors
                        .unicode_range
                        .as_deref()
                        .map(unicode_range),
                ),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn unicode_ranges_keep_their_code_points() {
        let ranges = unicode_ranges(
            "@font-face { font-family: a; src: url(a.woff2); unicode-range: U+0400-045F, U+25-FF, u+4??, U+20AC }
            @font-face { font-family: a; src: url(b.woff2) }",
        );
        let [Some(range), None] = ranges.as_slice() else {
            panic!("{ranges:?}");
        };
        // Wildcards expand; overlapping intervals merge.
        assert_eq!(
            range.ranges().unwrap(),
            [0x25..=0xFF, 0x400..=0x4FF, 0x20AC..=0x20AC]
        );
        for code_point in [0x25, 0x41, 0xFF, 0x400, 0x4FF, 0x20AC] {
            assert!(range.contains(code_point), "{code_point:#x}");
        }
        for code_point in [0x20, 0x24, 0x100, 0x3FF, 0x500, 0x20AB, 0x20AD] {
            assert!(!range.contains(code_point), "{code_point:#x}");
        }
    }

    /// The source picked from the `src` list of each `@font-face` rule in `css`
    fn preferred_sources(css: &str) -> Vec<Option<(String, FontFaceSourceFormatKeyword)>> {
        let lock = SharedRwLock::new();
        let base_url = Url::parse("https://example.com/css/style.css").unwrap();
        let sheet = Stylesheet::from_str(
            css,
            UrlExtraData(ServoArc::new(base_url)),
            Origin::Author,
            ServoArc::new(lock.wrap(MediaList::empty())),
            lock.clone(),
            None,
            None,
            QuirksMode::NoQuirks,
            AllowImportRules::No,
        );
        let guard = lock.read();
        sheet
            .contents(&guard)
            .rules(&guard)
            .iter()
            .filter_map(|rule| match rule {
                CssRule::FontFace(font_face) => font_face.read_with(&guard).descriptors.src.clone(),
                _ => None,
            })
            .map(|src| preferred_font_source(&src).map(|(url, format, _)| (url.to_string(), format)))
            .collect()
    }

    #[test]
    fn bootstrap_glyphicons_skip_eot_source() {
        let sources = preferred_sources(
            "@font-face {
                font-family: 'Glyphicons Halflings';
                src: url('../fonts/glyphicons-halflings-regular.eot');
                src: url('../fonts/glyphicons-halflings-regular.eot?#iefix') format('embedded-opentype'),
                    url('../fonts/glyphicons-halflings-regular.woff2') format('woff2'),
                    url('../fonts/glyphicons-halflings-regular.woff') format('woff'),
                    url('../fonts/glyphicons-halflings-regular.ttf') format('truetype'),
                    url('../fonts/glyphicons-halflings-regular.svg#glyphicons_halflingsregular') format('svg');
            }",
        );
        let expected = if cfg!(feature = "woff") {
            (
                "https://example.com/fonts/glyphicons-halflings-regular.woff2",
                FontFaceSourceFormatKeyword::Woff2,
            )
        } else {
            (
                "https://example.com/fonts/glyphicons-halflings-regular.ttf",
                FontFaceSourceFormatKeyword::Truetype,
            )
        };
        assert_eq!(sources, [Some((expected.0.to_string(), expected.1))]);
    }

    #[test]
    fn format_strings_map_to_formats() {
        use FontFaceSourceFormatKeyword as Kw;
        for (string, format) in [
            ("collection", Kw::Collection),
            ("embedded-opentype", Kw::EmbeddedOpentype),
            ("opentype", Kw::Opentype),
            ("OpenType", Kw::Opentype),
            ("opentype-variations", Kw::Opentype),
            ("otf", Kw::Opentype),
            ("svg", Kw::Svg),
            ("truetype", Kw::Truetype),
            ("truetype-variations", Kw::Truetype),
            ("ttf", Kw::Truetype),
            ("woff", Kw::Woff),
            ("woff-variations", Kw::Woff),
            ("woff2", Kw::Woff2),
            ("woff2-variations", Kw::Woff2),
            ("x-unknown", Kw::Unknown),
        ] {
            assert_eq!(font_format_from_string(string), format, "{string}");
        }
    }

    #[test]
    fn extension_ignores_query_and_fragment() {
        use FontFaceSourceFormatKeyword as Kw;
        for (url, format) in [
            ("https://example.com/a.eot?#iefix", Kw::EmbeddedOpentype),
            ("https://example.com/a.svg#font", Kw::Svg),
            ("https://example.com/a.TTF?v=4.7.0", Kw::Truetype),
            ("https://example.com/a.otf", Kw::Opentype),
            ("https://example.com/a.woff2?v=1#x", Kw::Woff2),
            ("https://example.com/fonts.v2/font", Kw::None),
            ("https://example.com/font?name=a.ttf", Kw::None),
            ("data:font/ttf;base64,AAEAAA.ttf", Kw::None),
        ] {
            let url = Url::parse(url).unwrap();
            assert_eq!(font_format_from_extension(&url), format, "{url}");
        }
    }

    #[test]
    fn unsupported_sources_are_skipped() {
        use FontFaceSourceFormatKeyword as Kw;
        let sources = preferred_sources(
            "@font-face { font-family: a; src: url(a.ttf) format('x-unknown'), url(a.otf); }
            @font-face { font-family: b; src: url(b.svg#b), url(b.eot), url(b.ttf?v=1#x); }
            @font-face { font-family: c; src: url(c.eot) format(embedded-opentype); }
            @font-face { font-family: d; src: url(d.eot) format(truetype); }",
        );
        assert_eq!(
            sources,
            [
                Some(("https://example.com/css/a.otf".to_string(), Kw::Opentype)),
                Some((
                    "https://example.com/css/b.ttf?v=1#x".to_string(),
                    Kw::Truetype
                )),
                None,
                Some(("https://example.com/css/d.eot".to_string(), Kw::Truetype)),
            ]
        );
    }

    #[test]
    fn italic_maps_to_italic() {
        assert_eq!(stylo_to_fontique_style(&FontStyleRange::Italic), Fq::Italic,);
    }

    #[test]
    fn oblique_zero_zero_maps_to_normal() {
        // Stylo parses bare CSS `normal` as `Oblique(0deg, 0deg)`; the
        // helper must round-trip that back to `FontStyle::Normal` so
        // parley's matching doesn't misclassify upright fonts.
        assert_eq!(stylo_to_fontique_style(&oblique(0.0, 0.0)), Fq::Normal);
    }

    #[test]
    fn oblique_single_angle_maps_to_oblique_with_min() {
        assert_eq!(
            stylo_to_fontique_style(&oblique(14.0, 14.0)),
            Fq::Oblique(Some(14.0)),
        );
    }

    #[test]
    fn oblique_range_uses_min_angle() {
        // For a range, fontique's single-angle representation takes the
        // lower bound — confirm `min` (not `max`) is what gets through.
        assert_eq!(
            stylo_to_fontique_style(&oblique(10.0, 20.0)),
            Fq::Oblique(Some(10.0)),
        );
    }
}

/// pyro: whether SVG source `bytes` has a `<foreignObject>` element (a cheap test).
#[cfg(feature = "svg")]
fn memchr_foreign_object(bytes: &[u8]) -> bool {
    bytes.windows(14).any(|w| w == b"foreignObject ")
        || bytes.windows(14).any(|w| w == b"foreignObject>")
        || bytes.windows(14).any(|w| w == b"foreignObject\n")
}
