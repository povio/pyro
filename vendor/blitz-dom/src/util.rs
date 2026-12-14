use crate::node::{Node, NodeData};
use color::{AlphaColor, Srgb};
use keyboard_types::Modifiers;
use std::borrow::Cow;
use style::color::AbsoluteColor;

#[cfg(target_os = "macos")]
pub(crate) const ACTION_MOD: Modifiers = Modifiers::META;
#[cfg(not(target_os = "macos"))]
pub(crate) const ACTION_MOD: Modifiers = Modifiers::CONTROL;

pub type Color = AlphaColor<Srgb>;

#[derive(Debug)]
pub struct SvgResource {
    pub bytes: std::sync::Arc<Vec<u8>>,
    pub opaque: bool,
    pub content_dpr: Option<f32>,
    charge: std::sync::Arc<pyro_raster::SourceLease>,
    pub bindings: Vec<(String, std::sync::Arc<SvgResource>)>,
}
impl SvgResource {
    pub fn new(bytes: impl Into<std::sync::Arc<Vec<u8>>>, opaque: bool, page: &pyro_raster::PageRasters) -> Option<Self> {
        let bytes = bytes.into();
        let charge = page.retain_source(bytes.clone()).ok()?;
        Some(Self { bytes, opaque, content_dpr: None, charge, bindings: Vec::new() })
    }

    pub fn with_content_dpr(mut self, content_dpr: Option<f32>) -> Self {
        self.content_dpr = content_dpr.filter(|d| d.is_finite() && *d > 0.0);
        self
    }

    pub fn belongs_to(&self, page: &pyro_raster::PageRasters) -> bool { self.charge.belongs_to(page) }

    /// pyro: HTML-in-Canvas privacy: whether this resource, or one it binds, came from an opaque
    /// response (another origin without CORS): what a canvas a page can read back must not show.
    pub fn is_opaque(&self) -> bool {
        self.opaque || self.bindings.iter().any(|(_, image)| image.is_opaque())
    }

    pub fn retained_bytes(&self) -> usize {
        self.bindings.iter().fold(self.bytes.capacity(), |total, (name, image)| {
            total.saturating_add(name.capacity()).saturating_add(image.bytes.capacity()).saturating_add(std::mem::size_of::<(String, std::sync::Arc<Self>)>())
        })
    }
}
type SvgResourceEntries = std::collections::HashMap<String, std::sync::Arc<SvgResource>>;

/// The SVG image resources a document's `<svg>`s resolve hrefs against, by href. pyro: it counts its
/// changes ([`Self::generation`]: a write guard adds one as it is released), which what is derived
/// from it (`BaseDocument::svg_images_for_paint`) is kept by.
#[derive(Default)]
pub struct SvgResourceMap {
    entries: std::sync::RwLock<SvgResourceEntries>,
    generation: std::sync::atomic::AtomicU64,
}

impl std::fmt::Debug for SvgResourceMap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SvgResourceMap").field("generation", &self.generation()).finish_non_exhaustive()
    }
}

impl SvgResourceMap {
    pub fn new(entries: SvgResourceEntries) -> Self {
        Self { entries: std::sync::RwLock::new(entries), generation: Default::default() }
    }

    pub fn read(&self) -> std::sync::LockResult<std::sync::RwLockReadGuard<'_, SvgResourceEntries>> {
        self.entries.read()
    }

    /// The resources for changing: the map counts the change when the guard is dropped, while the
    /// lock is still held, so a reader that sees a generation sees the resources it counts.
    pub fn write(&self) -> std::sync::LockResult<SvgResourceWrite<'_>> {
        let wrap = |guard| SvgResourceWrite { guard, generation: &self.generation };
        match self.entries.write() {
            Ok(guard) => Ok(wrap(guard)),
            Err(poisoned) => Err(std::sync::PoisonError::new(wrap(poisoned.into_inner()))),
        }
    }

    /// How many times the resources were changed (a write guard was released).
    pub fn generation(&self) -> u64 {
        self.generation.load(std::sync::atomic::Ordering::Acquire)
    }
}

pub struct SvgResourceWrite<'a> {
    guard: std::sync::RwLockWriteGuard<'a, SvgResourceEntries>,
    generation: &'a std::sync::atomic::AtomicU64,
}

impl std::ops::Deref for SvgResourceWrite<'_> {
    type Target = SvgResourceEntries;
    fn deref(&self) -> &SvgResourceEntries { &self.guard }
}

impl std::ops::DerefMut for SvgResourceWrite<'_> {
    fn deref_mut(&mut self) -> &mut SvgResourceEntries { &mut self.guard }
}

impl Drop for SvgResourceWrite<'_> {
    fn drop(&mut self) {
        self.generation.fetch_add(1, std::sync::atomic::Ordering::Release);
    }
}
pub type SvgResources = std::sync::Arc<SvgResourceMap>;

#[derive(Debug)]
pub struct SvgSource<T: ?Sized> {
    value: Box<T>,
    _charge: pyro_raster::Reservation,
}

impl<T: ?Sized> std::ops::Deref for SvgSource<T> {
    type Target = T;
    fn deref(&self) -> &T { &self.value }
}

impl<T: ?Sized> SvgSource<T> where for<'a> Box<T>: From<&'a T> {
    pub(crate) fn copy(value: &T, page: &pyro_raster::PageRasters) -> Option<std::sync::Arc<Self>> {
        let charge = page.reserve(std::mem::size_of_val(value) + std::mem::size_of::<Self>()).ok()?;
        Some(std::sync::Arc::new(Self { value: value.into(), _charge: charge }))
    }
}

pub struct SvgSprite {
    pub local: String,
    pub source: std::sync::Arc<SvgResource>,
    pub prefix: std::ops::Range<usize>,
    pub suffix: std::ops::Range<usize>,
    pub charge: pyro_raster::Reservation,
}

/// pyro: stack left below which [`ensure_stack`] moves to a new stack segment. It covers
/// everything one tree level runs between two checkpoints: a level of Taffy's and Blitz's layout
/// dispatch (about 3 KB), plus a leaf's own work (inline layout and shaping, table and grid
/// sizing, a paint of text), which is not recursive.
pub const STACK_RED_ZONE: usize = 256 * 1024;
/// pyro: size of each stack segment [`ensure_stack`] maps (lazily committed): about
/// 1,500 more levels of nested blocks per segment.
pub const STACK_GROW_BY: usize = 4 * 1024 * 1024;

/// pyro: run `f`, first moving to a new stack segment when less than
/// [`STACK_RED_ZONE`] is left. Recursive tree walks (layout, paint, the paint tree, damage,
/// rounding, box construction) run each level through this, so a deep tree never overflows the
/// thread's stack and aborts the process, whatever stack the caller left (JS recursion near
/// JavaScriptCore's limit, a 2 MB spawned thread). With room left it costs a thread-local read and
/// one stack-pointer compare.
#[inline(always)]
pub fn ensure_stack<R>(f: impl FnOnce() -> R) -> R {
    stacker::maybe_grow(STACK_RED_ZONE, STACK_GROW_BY, f)
}

/// Decode raw font bytes, decompressing WOFF/WOFF2 if the `woff` feature is enabled.
/// Returns the original slice unchanged for TTF/OTF input, and also on decompression
/// failure. With the `woff` feature disabled, all input passes through unchanged.
pub fn decode_font_bytes(bytes: &[u8]) -> Cow<'_, [u8]> {
    if bytes.len() < 4 {
        return Cow::Borrowed(bytes);
    }
    match &bytes[0..4] {
        #[cfg(feature = "woff")]
        b"wOFF" => wuff::decompress_woff1(bytes)
            .map(Cow::Owned)
            .unwrap_or_else(|_| {
                #[cfg(feature = "tracing")]
                tracing::warn!("Failed to decompress woff1 font");
                Cow::Borrowed(bytes)
            }),
        #[cfg(feature = "woff")]
        b"wOF2" => wuff::decompress_woff2(bytes)
            .map(Cow::Owned)
            .unwrap_or_else(|_| {
                #[cfg(feature = "tracing")]
                tracing::warn!("Failed to decompress woff2 font");
                Cow::Borrowed(bytes)
            }),
        _ => Cow::Borrowed(bytes),
    }
}

#[cfg(feature = "svg")]
use std::sync::{Arc, LazyLock};
#[cfg(feature = "svg")]
use usvg::fontdb;
#[cfg(feature = "svg")]
pub(crate) static FONT_DB: LazyLock<Arc<fontdb::Database>> = LazyLock::new(|| {
    let mut db = fontdb::Database::new();
    db.load_system_fonts();
    // pyro: and the fonts `add_svg_font` gave.
    for font in SVG_FONTS.lock().unwrap_or_else(|e| e.into_inner()).iter() {
        db.load_font_source(fontdb::Source::Binary(font.clone()));
    }
    Arc::new(db)
});

/// pyro: the font database SVG text is drawn with: [`FONT_DB`] and the web fonts documents
/// loaded (`@font-face`, `FontFace`), each face under its CSS family name ([`add_web_svg_font`]).
/// `None` until a web font loads. Replaced (copy on write) as fonts come; its generation keys
/// the parsed images ([`parse_svg_image`]), so SVG text drawn before a font loaded is drawn again
/// with it.
#[cfg(feature = "svg")]
static WEB_FONT_DB: std::sync::RwLock<Option<(Arc<fontdb::Database>, u64)>> = std::sync::RwLock::new(None);

/// pyro: the font database SVG text is drawn with now, and its generation (0: the system's).
/// pyro: loads `@font-face` rules with `data:` URLs from `<style>` elements inside an SVG
/// into a cloned `fontdb::Database` so `usvg` can render embedded web fonts (e.g. `<img>` SVGs).
#[cfg(feature = "svg")]
fn load_svg_style_fonts(source: &[u8], base_db: &fontdb::Database) -> Option<Arc<fontdb::Database>> {
    if !source.windows(10).any(|w| w.eq_ignore_ascii_case(b"@font-face")) {
        return None;
    }
    let text = std::str::from_utf8(source).ok()?;
    let doc = usvg::roxmltree::Document::parse_with_options(
        text,
        usvg::roxmltree::ParsingOptions { allow_dtd: true, ..Default::default() },
    )
    .ok()?;
    let mut db: Option<fontdb::Database> = None;
    for style_node in doc.descendants().filter(|n| n.is_element() && n.tag_name().name() == "style") {
        let Some(css) = style_node.text() else { continue };
        let mut rest = css;
        while let Some(idx) = rest.to_ascii_lowercase().find("@font-face") {
            rest = &rest[idx + 10..];
            let Some(open) = rest.find('{') else { break };
            rest = &rest[open + 1..];
            let Some(close) = rest.find('}') else { break };
            let block = &rest[..close];
            rest = &rest[close + 1..];

            // Strip /* ... */ comments before splitting declarations.
            let mut stripped = String::with_capacity(block.len());
            let mut b_rest = block;
            while let Some(c_start) = b_rest.find("/*") {
                stripped.push_str(&b_rest[..c_start]);
                if let Some(c_end) = b_rest[c_start + 2..].find("*/") {
                    b_rest = &b_rest[c_start + 2 + c_end + 2..];
                } else {
                    b_rest = "";
                    break;
                }
            }
            stripped.push_str(b_rest);

            let mut family: Option<String> = None;
            let mut font_bytes: Option<Vec<u8>> = None;
            // Parse declarations separated by ';' (respecting parentheses/quotes for data: URLs).
            let mut decls = stripped.as_str();
            while !decls.is_empty() {
                let mut end = decls.len();
                let mut in_sq = false;
                let mut in_dq = false;
                let mut paren = 0usize;
                for (i, ch) in decls.char_indices() {
                    match ch {
                        '\'' if !in_dq => in_sq = !in_sq,
                        '"' if !in_sq => in_dq = !in_dq,
                        '(' if !in_sq && !in_dq => paren += 1,
                        ')' if !in_sq && !in_dq => paren = paren.saturating_sub(1),
                        ';' if !in_sq && !in_dq && paren == 0 => {
                            end = i;
                            break;
                        }
                        _ => {}
                    }
                }
                let decl = &decls[..end];
                decls = if end < decls.len() { &decls[end + 1..] } else { "" };
                let Some((name, val)) = decl.split_once(':') else { continue };
                let name = name.trim();
                let val = val.trim();
                if name.eq_ignore_ascii_case("font-family") {
                    let f = val.trim_matches(|c| c == '\'' || c == '"').trim();
                    if !f.is_empty() {
                        family = Some(f.to_string());
                    }
                } else if name.eq_ignore_ascii_case("src") {
                    let lower = val.to_ascii_lowercase();
                    let mut search_from = 0;
                    while let Some(u) = lower[search_from..].find("url(") {
                        let start = search_from + u + 4;
                        let after = val[start..].trim_start();
                        let quote = after.chars().next().filter(|&c| c == '\'' || c == '"');
                        let url_str = if let Some(q) = quote {
                            let inner = &after[1..];
                            inner.split_once(q).map(|(s, _)| s)
                        } else {
                            after.split_once(')').map(|(s, _)| s.trim())
                        };
                        if let Some(u_str) = url_str
                            && u_str.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("data:"))
                            && let Ok(parsed) = data_url::DataUrl::process(u_str)
                            && let Ok((bytes, _)) = parsed.decode_to_vec()
                        {
                            font_bytes = Some(bytes);
                            break;
                        }
                        search_from = start;
                    }
                }
            }
            if let (Some(family), Some(bytes)) = (family, font_bytes) {
                let target = db.get_or_insert_with(|| base_db.clone());
                let source = fontdb::Source::Binary(Arc::new(bytes));
                for id in target.load_font_source(source) {
                    let Some(mut info) = target.face(id).cloned() else { continue };
                    target.remove_face(id);
                    info.families = vec![(family.clone(), fontdb::Language::English_UnitedStates)];
                    target.push_face_info(info);
                }
            }
        }
    }
    db.map(Arc::new)
}

/// pyro: `simplecss` (used by `usvg`) leaves the closing `}` of an `@font-face { ... }` block
/// unconsumed, causing all subsequent rules in the same `<style>` element to be skipped.
/// Since `load_svg_style_fonts` already loaded those `@font-face` rules into `fontdb`,
/// strip `@font-face { ... }` blocks from `<style>` elements before `usvg` parses them.
#[cfg(feature = "svg")]
fn strip_svg_font_face_rules(source: &[u8]) -> Option<Vec<u8>> {
    let text = std::str::from_utf8(source).ok()?;
    let lower = text.to_ascii_lowercase();
    if !lower.contains("@font-face") {
        return None;
    }
    let mut out = String::with_capacity(text.len());
    let mut pos = 0usize;
    let bytes = text.as_bytes();
    while let Some(rel) = lower[pos..].find("@font-face") {
        let at_start = pos + rel;
        // Only strip inside `<style>...</style>` or CSS blocks; advance to `{` and matching `}`.
        let Some(open_rel) = text[at_start + 10..].find('{') else {
            break;
        };
        let mut i = at_start + 10 + open_rel + 1;
        let mut depth = 1usize;
        let mut in_sq = false;
        let mut in_dq = false;
        while i < bytes.len() && depth > 0 {
            let b = bytes[i];
            if !in_sq && !in_dq && b == b'/' && bytes.get(i + 1) == Some(&b'*') {
                if let Some(end) = text[i + 2..].find("*/") {
                    i += 2 + end + 2;
                    continue;
                } else {
                    i = bytes.len();
                    break;
                }
            }
            match b {
                b'\\' if in_sq || in_dq => {
                    i += 1;
                }
                b'\'' if !in_dq => in_sq = !in_sq,
                b'"' if !in_sq => in_dq = !in_dq,
                b'{' if !in_sq && !in_dq => depth += 1,
                b'}' if !in_sq && !in_dq => depth -= 1,
                _ => {}
            }
            i += 1;
        }
        if depth == 0 {
            out.push_str(&text[pos..at_start]);
            pos = i;
        } else {
            break;
        }
    }
    if pos == 0 {
        return None;
    }
    out.push_str(&text[pos..]);
    Some(out.into_bytes())
}

/// pyro: `usvg`'s `simplecss` skips CSS `font:` shorthand declarations inside SVG `<style>`
/// blocks (e.g. `svg { font: 25px/1 CustomFont }`). Expand simple `font:` declarations inside
/// `<style>` into `font-style`/`font-weight`/`font-size`/`font-family` so `usvg` applies them.
#[cfg(feature = "svg")]
fn expand_svg_font_shorthand(source: &[u8]) -> Option<Vec<u8>> {
    if !source.windows(5).any(|w| w.eq_ignore_ascii_case(b"font:"))
        && !source.windows(6).any(|w| w.eq_ignore_ascii_case(b"font :"))
    {
        return None;
    }
    let text = std::str::from_utf8(source).ok()?;
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len() + 64);
    let mut pos = 0usize;
    let mut changed = false;

    while let Some(rel_open) = lower[pos..].find("<style") {
        let tag_start = pos + rel_open;
        let after_tag = tag_start + 6;
        let next_b = text.as_bytes().get(after_tag).copied();
        if !matches!(next_b, Some(b'>' | b' ' | b'\t' | b'\r' | b'\n')) {
            out.push_str(&text[pos..after_tag]);
            pos = after_tag;
            continue;
        }
        let Some(rel_gt) = text[after_tag..].find('>') else { break };
        let content_start = after_tag + rel_gt + 1;
        let Some(rel_close) = lower[content_start..].find("</style") else { break };
        let content_end = content_start + rel_close;
        out.push_str(&text[pos..content_start]);
        let css = &text[content_start..content_end];
        if let Some(rewritten) = rewrite_css_font_shorthands(css) {
            out.push_str(&rewritten);
            changed = true;
        } else {
            out.push_str(css);
        }
        pos = content_end;
    }
    if !changed {
        return None;
    }
    out.push_str(&text[pos..]);
    Some(out.into_bytes())
}

#[cfg(feature = "svg")]
fn rewrite_css_font_shorthands(css: &str) -> Option<String> {
    let mut out = String::with_capacity(css.len() + 32);
    let mut changed = false;
    let mut rest = css;
    while let Some(open) = rest.find('{') {
        let (before, after_open) = rest.split_at(open + 1);
        out.push_str(before);
        let Some(close) = after_open.find('}') else {
            out.push_str(after_open);
            rest = "";
            break;
        };
        let (block, after_close) = after_open.split_at(close);
        let mut decls = block;
        while !decls.is_empty() {
            let mut end = decls.len();
            let (mut in_sq, mut in_dq, mut paren) = (false, false, 0usize);
            for (i, ch) in decls.char_indices() {
                match ch {
                    '\'' if !in_dq => in_sq = !in_sq,
                    '"' if !in_sq => in_dq = !in_dq,
                    '(' if !in_sq && !in_dq => paren += 1,
                    ')' if !in_sq && !in_dq => paren = paren.saturating_sub(1),
                    ';' if !in_sq && !in_dq && paren == 0 => {
                        end = i;
                        break;
                    }
                    _ => {}
                }
            }
            let decl = &decls[..end];
            let has_semi = end < decls.len();
            decls = if has_semi { &decls[end + 1..] } else { "" };
            if let Some((name, val)) = decl.split_once(':')
                && name.trim().eq_ignore_ascii_case("font")
                && let Some(expanded) = expand_single_font_shorthand(val.trim())
            {
                out.push_str(&expanded);
                changed = true;
                continue;
            }
            out.push_str(decl);
            if has_semi {
                out.push(';');
            }
        }
        out.push('}');
        rest = &after_close[1..];
    }
    out.push_str(rest);
    changed.then_some(out)
}

#[cfg(feature = "svg")]
fn expand_single_font_shorthand(val: &str) -> Option<String> {
    let important = val.trim_end().ends_with("!important");
    let clean = val
        .trim_end()
        .strip_suffix("!important")
        .unwrap_or(val)
        .trim();
    if clean.is_empty()
        || matches!(
            clean.to_ascii_lowercase().as_str(),
            "caption" | "icon" | "menu" | "message-box" | "small-caption" | "status-bar"
        )
    {
        return None;
    }
    let mut font_style: Option<&str> = None;
    let mut font_weight: Option<&str> = None;
    let mut idx = 0usize;
    let bytes = clean.as_bytes();
    while idx < bytes.len() {
        while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
            idx += 1;
        }
        let tok_start = idx;
        while idx < bytes.len() && !bytes[idx].is_ascii_whitespace() && bytes[idx] != b'/' {
            idx += 1;
        }
        let tok = &clean[tok_start..idx];
        if tok.is_empty() {
            break;
        }
        let lower = tok.to_ascii_lowercase();
        if matches!(lower.as_str(), "normal" | "small-caps")
            || matches!(
                lower.as_str(),
                "ultra-condensed" | "extra-condensed" | "condensed" | "semi-condensed"
                    | "semi-expanded" | "expanded" | "extra-expanded" | "ultra-expanded"
            )
        {
            continue;
        }
        if matches!(lower.as_str(), "italic" | "oblique") {
            font_style = Some(tok);
            continue;
        }
        if matches!(lower.as_str(), "bold" | "bolder" | "lighter")
            || (tok.bytes().all(|b| b.is_ascii_digit()) && (1..=1000).contains(&tok.parse::<u16>().unwrap_or(0)))
        {
            font_weight = Some(tok);
            continue;
        }
        // Must be font-size (optionally followed by /line-height), then font-family.
        let size = tok;
        let looks_like_size = size.as_bytes().first().is_some_and(|b| b.is_ascii_digit() || *b == b'.')
            || matches!(
                lower.as_str(),
                "xx-small" | "x-small" | "small" | "medium" | "large" | "x-large" | "xx-large" | "xxx-large"
                    | "smaller" | "larger"
            );
        if !looks_like_size {
            return None;
        }
        let mut after = clean[idx..].trim_start();
        if let Some(after_slash) = after.strip_prefix('/') {
            let lh = after_slash.trim_start();
            let lh_end = lh.find(|c: char| c.is_ascii_whitespace()).unwrap_or(lh.len());
            after = lh[lh_end..].trim_start();
        }
        if after.is_empty() {
            return None;
        }
        let imp = if important { " !important" } else { "" };
        let mut out = String::new();
        use std::fmt::Write;
        if let Some(st) = font_style {
            let _ = write!(out, "font-style:{st}{imp};");
        }
        if let Some(wt) = font_weight {
            let _ = write!(out, "font-weight:{wt}{imp};");
        }
        let _ = write!(out, "font-size:{size}{imp};font-family:{after}{imp};");
        return Some(out);
    }
    None
}

#[cfg(feature = "svg")]
fn svg_font_db() -> (Arc<fontdb::Database>, u64) {
    match &*WEB_FONT_DB.read().unwrap_or_else(|e| e.into_inner()) {
        Some((db, generation)) => (Arc::clone(db), *generation),
        None => (Arc::clone(&*FONT_DB), 0),
    }
}

/// pyro: a web font's faces (`bytes`) for SVG text, under the CSS `family` name the document
/// loaded it as (usvg matches `font-family` against the database: the font's own name may differ,
/// `DelayedAhem` for Ahem; WPT css-masking `clip-path-svg-text-font-loading`).
#[cfg(feature = "svg")]
pub(crate) fn add_web_svg_font(bytes: &[u8], family: &str) {
    let mut guard = WEB_FONT_DB.write().unwrap_or_else(|e| e.into_inner());
    let (mut db, generation) = match guard.as_ref() {
        Some((db, generation)) => ((**db).clone(), *generation),
        None => ((**FONT_DB).clone(), 0),
    };
    let source = fontdb::Source::Binary(Arc::new(bytes.to_vec()));
    for id in db.load_font_source(source) {
        let Some(mut info) = db.face(id).cloned() else { continue };
        db.remove_face(id);
        info.families = vec![(family.to_string(), fontdb::Language::English_UnitedStates)];
        db.push_face_info(info);
    }
    *guard = Some((Arc::new(db), generation + 1));
}

/// pyro: fonts added to usvg's font database when it is made.
#[cfg(feature = "svg")]
static SVG_FONTS: std::sync::Mutex<Vec<Arc<dyn AsRef<[u8]> + Send + Sync>>> = std::sync::Mutex::new(Vec::new());

/// pyro: adds `font` (TTF/OTF/TTC bytes) to the fonts SVG text is drawn with, beside the system
/// fonts, as if it were installed. Call before the first SVG is parsed: the database is made then.
#[cfg(feature = "svg")]
pub fn add_svg_font(font: Arc<dyn AsRef<[u8]> + Send + Sync>) {
    SVG_FONTS.lock().unwrap_or_else(|e| e.into_inner()).push(font);
}

/// Which kind of CSS image layer list (`background-image` or `mask-image`) to
/// flush from style to dedicated storage on the node.
#[derive(Clone, Copy, Debug)]
pub enum ImageLayerKind {
    Background,
    Mask,
    /// pyro: `border-image-source`, a list of one image.
    BorderImage,
    /// pyro: `list-style-image`, a list of one image.
    ListStyle,
    /// pyro: a `shape-outside` image, a list of one.
    Shape,
    /// pyro: `cursor: url(...)` images.
    Cursor,
    /// pyro: `content: cross-fade(...)` images.
    ContentCrossFade,
}

impl ImageLayerKind {
    pub fn image_type(self, idx: usize) -> ImageType {
        match self {
            Self::Background => ImageType::Background(idx),
            Self::Mask => ImageType::Mask(idx),
            Self::BorderImage => ImageType::BorderImage(idx),
            Self::ListStyle => ImageType::ListStyle(idx),
            Self::Shape => ImageType::Shape(idx),
            Self::Cursor => ImageType::Cursor(idx),
            Self::ContentCrossFade => ImageType::ContentCrossFade(idx),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum ImageType {
    Image,
    Background(usize),
    Mask(usize),
    /// pyro: `border-image-source`.
    BorderImage(usize),
    /// pyro: `list-style-image`.
    ListStyle(usize),
    /// pyro: `shape-outside`.
    Shape(usize),
    /// pyro: `cursor: url(...)`.
    Cursor(usize),
    /// pyro: `content: cross-fade(...)`.
    ContentCrossFade(usize),
    /// pyro: an SVG document an element's `clip-path` or `filter` references an element of
    /// (`ElementData::reference_images`).
    Reference(usize),
}

/// A point
#[derive(Clone, Debug, Copy, Eq, PartialEq)]
pub struct Point<T> {
    /// The x coordinate
    pub x: T,
    /// The y coordinate
    pub y: T,
}

impl Point<f64> {
    pub const ZERO: Self = Point { x: 0.0, y: 0.0 };
}

/// pyro: the image a `filter()` image filters (through nested ones) or an `image-set()` selected,
/// else `image` itself: the image whose resource an image layer loads and draws.
pub fn unfiltered_image(image: &style::values::computed::Image) -> &style::values::computed::Image {
    use style::values::generics::image::GenericImage;
    match image {
        GenericImage::Filter(filtered) => unfiltered_image(&filtered.image),
        GenericImage::ImageSet(set) => match set.items.get(set.selected_index) {
            Some(item) => unfiltered_image(&item.image),
            None => image,
        },
        image => image,
    }
}

/// pyro: the images an image layer list (`background-image`, `mask-image`) loads, a slot each in
/// the element's stored images (`ElementData::background_images`, `mask_images`): each layer's
/// image (`unfiltered_image`), then the `url()` images of the layers' `cross-fade()`s (nested ones
/// too), in order. blitz-paint finds a `cross-fade()` argument's image among them by its URL.
pub fn image_slots(images: &[style::values::computed::Image]) -> Vec<&style::values::computed::Image> {
    use style::values::generics::image::{GenericCrossFadeImage, GenericImage};
    fn nested_urls<'a>(image: &'a style::values::computed::Image, out: &mut Vec<&'a style::values::computed::Image>) {
        match image {
            GenericImage::CrossFade(cross_fade) => {
                for element in cross_fade.elements.iter() {
                    if let GenericCrossFadeImage::Image(image) = &element.image {
                        let image = unfiltered_image(image);
                        match image {
                            GenericImage::Url(_) => out.push(image),
                            GenericImage::CrossFade(_) | GenericImage::Image(_) => {
                                crate::util::ensure_stack(|| nested_urls(image, out));
                            }
                            _ => {}
                        }
                    }
                }
            }
            GenericImage::Image(fallback) => {
                for image in fallback.images.iter() {
                    if matches!(image, GenericImage::Url(_)) {
                        out.push(image);
                    }
                }
            }
            _ => {}
        }
    }
    let mut slots: Vec<&style::values::computed::Image> = images.iter().map(unfiltered_image).collect();
    for image in images {
        nested_urls(unfiltered_image(image), &mut slots);
    }
    slots
}

/// pyro: whether `style`'s `content` is one image, which replaces the element's content (CSS
/// Content 3 §2; `BaseDocument::flush_content_image`), unless the element is `display: contents`
/// (WPT css-display `display-contents-replaced-content`).
pub fn content_replaces(style: &style::properties::ComputedValues) -> bool {
    use style::values::computed::{Content, ContentItem};
    !style.get_box().display.is_contents()
        && matches!(&style.get_counters().content, Content::Items(items) if matches!(&items.items[..], [ContentItem::Image(_)]))
}

/// pyro: the gradient `style`'s `content` is when it is one gradient image (through `image-set()`
/// and `filter()`): the box shows it in place of content (CSS Content 3 §2).
pub fn content_gradient(style: &style::properties::ComputedValues) -> Option<&style::values::computed::Gradient> {
    use style::values::computed::{Content, ContentItem};
    use style::values::generics::image::GenericImage;
    if style.get_box().display.is_contents() {
        return None;
    }
    let Content::Items(items) = &style.get_counters().content else { return None };
    let [ContentItem::Image(image)] = &items.items[..] else { return None };
    match unfiltered_image(image) {
        GenericImage::Gradient(gradient) => Some(gradient),
        _ => None,
    }
}

/// pyro: the `cross-fade()` image `style`'s `content` is when it is one `cross-fade()` image:
/// the box shows it in place of content (CSS Content 3 §2).
pub fn content_cross_fade(style: &style::properties::ComputedValues) -> Option<&style::values::computed::Image> {
    use style::values::computed::{Content, ContentItem};
    use style::values::generics::image::GenericImage;
    if style.get_box().display.is_contents() {
        return None;
    }
    let Content::Items(items) = &style.get_counters().content else { return None };
    let [ContentItem::Image(image)] = &items.items[..] else { return None };
    match unfiltered_image(image) {
        GenericImage::CrossFade(_) => Some(image),
        _ => None,
    }
}

/// pyro: the image pixels per CSS px of `image`: the `<resolution>` of the `image-set()` option
/// selected (through nested ones), 1 for any other image. A raster image's natural size is its
/// pixel size divided by it.
pub fn image_resolution(image: &style::values::computed::Image) -> f32 {
    use style::values::generics::image::GenericImage;
    match image {
        GenericImage::Filter(filtered) => image_resolution(&filtered.image),
        GenericImage::ImageSet(set) => match set.items.get(set.selected_index) {
            Some(item) => {
                let own = item.resolution.dppx();
                (if own > 0.0 { own } else { 1.0 }) * image_resolution(&item.image)
            }
            None => 1.0,
        },
        _ => 1.0,
    }
}

/// pyro: the view box `object-view-box` gives replaced content of the natural size
/// `natural_width` x `natural_height` (CSS px): its left, top, width and height in the content's
/// own space. `None` without the property, and for a box without an area (the property is then
/// ignored, as in Chromium). The view box stands for the content where it is sized and placed:
/// it is the natural size, and what `object-fit` and `object-position` fit to the content box.
pub fn object_view_box(
    style: &style::properties::ComputedValues,
    natural_width: f32,
    natural_height: f32,
) -> Option<(f32, f32, f32, f32)> {
    use style::values::computed::CSSPixelLength;
    use style::values::generics::basic_shape::{GenericBasicShape, GenericClipPath};
    let GenericClipPath::Shape(shape, _) = &style.get_position().object_view_box else {
        return None;
    };
    let GenericBasicShape::Rect(inset) = &**shape else {
        return None;
    };
    // pyro: the insets' lengths are computed, so zoomed (`zoom`), and the natural size is not:
    // resolved against the zoomed size and unzoomed (WPT css-images `object-view-box-zoom`).
    let zoom = style.effective_zoom.value().max(f32::MIN_POSITIVE);
    let (w, h) = (CSSPixelLength::new(natural_width * zoom), CSSPixelLength::new(natural_height * zoom));
    let top = inset.rect.0.resolve(h).px() / zoom;
    let right = inset.rect.1.resolve(w).px() / zoom;
    let bottom = inset.rect.2.resolve(h).px() / zoom;
    let left = inset.rect.3.resolve(w).px() / zoom;
    let (width, height) = (natural_width - left - right, natural_height - top - bottom);
    (width > 0.0 && height > 0.0 && [left, top, width, height].iter().all(|v| v.is_finite()))
        .then_some((left, top, width, height))
}

/// pyro: whether `style` shows images as stored, not as their EXIF orientation says
/// (`image-orientation: none`).
pub fn image_unoriented(style: &style::properties::ComputedValues) -> bool {
    style.get_inherited_box().image_orientation == style::values::computed::ImageOrientation::None
}

// Debug print an RcDom
pub fn walk_tree(indent: usize, node: &Node) {
    // Skip all-whitespace text nodes entirely
    if let NodeData::Text(data) = &node.data {
        if data.content.chars().all(|c| c.is_ascii_whitespace()) {
            return;
        }
    }

    print!("{}", " ".repeat(indent));
    let id = node.id;
    match &node.data {
        NodeData::Document(_) => println!("#Document {id}"),

        NodeData::Text(data) => {
            if data.content.chars().all(|c| c.is_ascii_whitespace()) {
                println!("{id} #text: <whitespace>");
            } else {
                let content = data.content.trim();
                if content.len() > 10 {
                    println!(
                        "#text {id}: {}...",
                        content
                            .split_at(content.char_indices().take(10).last().unwrap().0)
                            .0
                            .escape_default()
                    )
                } else {
                    println!("#text {id}: {}", data.content.trim().escape_default())
                }
            }
        }

        NodeData::Comment { .. } => println!("<!-- COMMENT {id} -->"),

        NodeData::AnonymousBlock(_) => println!("{id} AnonymousBlock"),

        NodeData::Element(data) => {
            print!("<{} {id}", data.name.local);
            for attr in data.attrs.iter() {
                print!(" {}=\"{}\"", attr.name.local, attr.value);
            }
            if !node.children.is_empty() {
                println!(">");
            } else {
                println!("/>");
            }
        } // NodeData::Doctype {
          //     ref name,
          //     ref public_id,
          //     ref system_id,
          // } => println!("<!DOCTYPE {} \"{}\" \"{}\">", name, public_id, system_id),
          // NodeData::ProcessingInstruction { .. } => unreachable!(),
    }

    if !node.children.is_empty() {
        for child_id in node.children.iter() {
            walk_tree(indent + 2, node.with(*child_id));
        }

        if let NodeData::Element(data) = &node.data {
            println!("{}</{}>", " ".repeat(indent), data.name.local);
        }
    }
}

/// Parse an SVG image.
#[cfg(all(test, feature = "svg"))]
pub fn parse_svg_image(source: &[u8]) -> Result<crate::node::SvgImageData, usvg::Error> {
    parse_svg_resources(source, None, &Default::default())
}

#[cfg(feature = "svg")]
pub fn parse_svg_image_for_page(source: &[u8], page: &pyro_raster::PageRasters) -> Result<crate::node::SvgImageData, usvg::Error> {
    parse_svg_resources(source, None, page)
}

#[cfg(feature = "svg")]
type RasterConstructor = fn(Arc<Vec<u8>>) -> usvg::ImageKind;

#[cfg(feature = "svg")]
pub(crate) fn bounded_svgz(data: &[u8], page: &pyro_raster::PageRasters) -> Result<(Vec<u8>, pyro_raster::Reservation), usvg::Error> {
    use std::io::Read;
    let footer = data.last_chunk::<4>().ok_or(usvg::Error::MalformedGZip)?;
    let length = u32::from_le_bytes(*footer) as usize;
    if length > 8 << 20 { return Err(usvg::Error::ElementsLimitReached); }
    let charge = page.reserve(length).map_err(|_| usvg::Error::ElementsLimitReached)?;
    let mut decoder = flate2::read::GzDecoder::new(data);
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(length).map_err(|_| usvg::Error::ElementsLimitReached)?;
    let mut chunk = [0; 8192];
    loop {
        let count = decoder.read(&mut chunk).map_err(|_| usvg::Error::MalformedGZip)?;
        if count == 0 { break; }
        if count > length - bytes.len() { return Err(usvg::Error::MalformedGZip); }
        bytes.extend_from_slice(&chunk[..count]);
    }
    if bytes.len() != length || bytes.starts_with(&[0x1f, 0x8b]) { return Err(usvg::Error::MalformedGZip); }
    Ok((bytes, charge))
}

#[cfg(feature = "svg")]
fn parse_svg_dim(val: &str, basis: f32) -> Option<f32> {
    let s = val.trim();
    if let Some(pct) = s.strip_suffix('%') {
        let n = pct.trim().parse::<f32>().ok()?;
        return (n.is_finite() && n > 0.0).then_some(n / 100.0 * basis);
    }
    let num = s.strip_suffix("px").unwrap_or(s).trim().parse::<f32>().ok()?;
    (num.is_finite() && num > 0.0).then_some(num)
}

#[cfg(feature = "svg")]
fn svg_root_viewport_size(source: &[u8]) -> Option<usvg::Size> {
    let text = std::str::from_utf8(source).ok()?;
    let doc = usvg::roxmltree::Document::parse_with_options(
        text,
        usvg::roxmltree::ParsingOptions { allow_dtd: true, ..Default::default() },
    )
    .ok()?;
    let root = doc.root_element();
    if root.tag_name().name() != "svg" {
        return None;
    }
    let w = root.attribute("width").and_then(|v| {
        let s = v.trim();
        (!s.ends_with('%')).then(|| parse_svg_dim(s, 100.0)).flatten()
    })?;
    let h = root.attribute("height").and_then(|v| {
        let s = v.trim();
        (!s.ends_with('%')).then(|| parse_svg_dim(s, 100.0)).flatten()
    })?;
    usvg::Size::from_wh(w, h)
}

/// Resolves CSS viewport units (`vw`, `vh`, `vmin`, `vmax`) inside an embedded `data:image/svg+xml`
/// document against its `<image>` viewport `(vw, vh)`, and promotes inline `style` `width`/`height`
/// declarations onto XML attributes so `usvg` applies SVG 2 geometry properties.
#[cfg(feature = "svg")]
fn resolve_svg_viewport_units(svg: &str, vw: f32, vh: f32) -> Option<String> {
    let lower = svg.to_ascii_lowercase();
    if !(lower.contains("vw") || lower.contains("vh") || lower.contains("vmin") || lower.contains("vmax")) {
        return None;
    }
    let bytes = svg.as_bytes();
    let mut out = String::with_capacity(svg.len() + 32);
    let mut i = 0;
    let mut changed = false;
    while i < bytes.len() {
        let prev_is_ident = i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_' || bytes[i - 1] == b'-');
        if !prev_is_ident && (bytes[i].is_ascii_digit() || (bytes[i] == b'.' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_digit())) {
            let start = i;
            let mut dot = false;
            while i < bytes.len() && (bytes[i].is_ascii_digit() || (!dot && bytes[i] == b'.')) {
                if bytes[i] == b'.' { dot = true; }
                i += 1;
            }
            let num_str = &svg[start..i];
            let rest = &lower[i..];
            let unit = if rest.starts_with("vmin") {
                Some((4usize, vw.min(vh)))
            } else if rest.starts_with("vmax") {
                Some((4usize, vw.max(vh)))
            } else if rest.starts_with("vw") {
                Some((2usize, vw))
            } else if rest.starts_with("vh") {
                Some((2usize, vh))
            } else {
                None
            };
            if let Some((ulen, basis)) = unit {
                let after = i + ulen;
                let next_is_ident = after < bytes.len() && (bytes[after].is_ascii_alphanumeric() || bytes[after] == b'_' || bytes[after] == b'-');
                if !next_is_ident && let Ok(n) = num_str.parse::<f32>() {
                    use std::fmt::Write;
                    let _ = write!(out, "{}", n * basis / 100.0);
                    i = after;
                    changed = true;
                    continue;
                }
            }
            out.push_str(num_str);
            continue;
        }
        let ch = svg[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    if !changed {
        return None;
    }
    // Promote `width`/`height` from inline `style="..."` / `style='...'` onto XML attributes
    // because usvg only reads SVG 1.1 presentation properties from `style`.
    if let Ok(doc) = usvg::roxmltree::Document::parse_with_options(
        &out,
        usvg::roxmltree::ParsingOptions { allow_dtd: true, ..Default::default() },
    ) {
        let mut edits: Vec<(usize, String)> = Vec::new();
        for node in doc.descendants().filter(|n| n.is_element()) {
            let Some(style_attr) = node.attributes().find(|a| a.name() == "style") else { continue };
            let mut extra = String::new();
            for decl in style_attr.value().split(';') {
                let Some((k, v)) = decl.split_once(':') else { continue };
                let k = k.trim();
                let v = v.trim();
                if matches!(k, "width" | "height" | "x" | "y" | "rx" | "ry" | "cx" | "cy" | "r")
                    && !v.is_empty()
                    && node.attribute(k).is_none()
                {
                    use std::fmt::Write;
                    let _ = write!(extra, " {k}=\"{v}\"");
                }
            }
            if !extra.is_empty() {
                edits.push((style_attr.range().end, extra));
            }
        }
        if !edits.is_empty() {
            edits.sort_by_key(|(pos, _)| *pos);
            let mut promoted = String::with_capacity(out.len() + 32);
            let mut pos = 0;
            for (at, extra) in edits {
                if at >= pos && at <= out.len() {
                    promoted.push_str(&out[pos..at]);
                    promoted.push_str(&extra);
                    pos = at;
                }
            }
            promoted.push_str(&out[pos..]);
            return Some(promoted);
        }
    }
    Some(out)
}

/// Gives an embedded `<svg>` without `width`/`height`/`viewBox` explicit `width`/`height`
/// matching its `<image>` viewport so `usvg` does not fall back to its 100x100 default viewBox.
#[cfg(feature = "svg")]
fn inject_svg_viewport_size(svg: &str, vw: f32, vh: f32) -> Option<String> {
    let doc = usvg::roxmltree::Document::parse_with_options(
        svg,
        usvg::roxmltree::ParsingOptions { allow_dtd: true, ..Default::default() },
    )
    .ok()?;
    let root = doc.root_element();
    if root.tag_name().name() != "svg"
        || root.attribute("viewBox").is_some()
        || (root.attribute("width").is_some() && root.attribute("height").is_some())
    {
        return None;
    }
    let start = root.range().start;
    let rest = &svg[start..];
    if !rest.starts_with("<svg") {
        return None;
    }
    let next = rest.as_bytes().get(4).copied()?;
    if !(next.is_ascii_whitespace() || next == b'>' || next == b'/') {
        return None;
    }
    let mut extra = String::new();
    use std::fmt::Write;
    if root.attribute("width").is_none() {
        let _ = write!(extra, " width=\"{vw}\"");
    }
    if root.attribute("height").is_none() {
        let _ = write!(extra, " height=\"{vh}\"");
    }
    let mut out = String::with_capacity(svg.len() + extra.len());
    out.push_str(&svg[..start + 4]);
    out.push_str(&extra);
    out.push_str(&svg[start + 4..]);
    Some(out)
}

/// pyro: per SVG 2, `<image>` ignores the referenced SVG root's `preserveAspectRatio` (treating
/// it as `none`) unless the `<image>`'s `preserveAspectRatio` begins with `defer`.
#[cfg(feature = "svg")]
fn set_svg_preserve_aspect_ratio_none(svg: &str, fallback_size: Option<(f64, f64)>) -> Option<String> {
    let doc = usvg::roxmltree::Document::parse_with_options(
        svg,
        usvg::roxmltree::ParsingOptions { allow_dtd: true, ..Default::default() },
    )
    .ok()?;
    let root = doc.root_element();
    if root.tag_name().name() != "svg" {
        return None;
    }
    let vb_attr = root.attributes().find(|a| a.name() == "viewBox")?;
    // usvg ignores `preserveAspectRatio="none"` on the root `<svg>` element and always applies
    // `xMidYMid meet` to its `viewBox`. When both `width` and `height` are concrete non-% numbers
    // (or `fallback_size` gives the `<image>` viewport when omitted), bake the `none` stretch into
    // an inner `<g>` and drop `viewBox`.
    let parse_attr_dim = |name: &str| -> Option<f64> {
        let s = root.attribute(name)?;
        (!s.contains('%'))
            .then(|| s.trim().trim_end_matches("px").parse::<f64>().ok())
            .flatten()
            .filter(|&v| v > 0.0)
    };
    let dims = match (parse_attr_dim("width"), parse_attr_dim("height")) {
        (Some(w), Some(h)) => Some((w, h)),
        (None, None) => fallback_size.filter(|&(w, h)| w > 0.0 && h > 0.0),
        _ => None,
    };
    if let Some((w, h)) = dims
        && let Ok(vb) = vb_attr.value().parse::<svgtypes::ViewBox>()
        && vb.w > 0.0
        && vb.h > 0.0
    {
        let start = root.range().start;
        let end = root.range().end;
        let open_end = svg[start..end].find('>')? + start;
        if !svg[start..open_end].ends_with('/') {
            let close_start = svg[open_end + 1..end].rfind("</")? + open_end + 1;
            let sx = w / vb.w;
            let sy = h / vb.h;
            // Rebuild `<svg ...>` without `viewBox` and `preserveAspectRatio`.
            let mut drop_ranges: Vec<std::ops::Range<usize>> = Vec::new();
            drop_ranges.push(vb_attr.range());
            if let Some(par) = root.attributes().find(|a| a.name() == "preserveAspectRatio") {
                drop_ranges.push(par.range());
            }
            drop_ranges.sort_by_key(|r| r.start);
            let mut out = String::with_capacity(svg.len() + 96);
            let mut pos = 0;
            for r in drop_ranges {
                out.push_str(&svg[pos..r.start]);
                pos = r.end;
            }
            out.push_str(&svg[pos..open_end + 1]);
            use std::fmt::Write;
            let _ = write!(out, "<g transform=\"scale({sx},{sy}) translate({},{})\">", -vb.x, -vb.y);
            out.push_str(&svg[open_end + 1..close_start]);
            out.push_str("</g>");
            out.push_str(&svg[close_start..]);
            return Some(out);
        }
    }
    if let Some(attr) = root.attributes().find(|a| a.name() == "preserveAspectRatio") {
        if attr.value().trim() == "none" {
            return None;
        }
        let range = attr.range_value();
        let mut out = String::with_capacity(svg.len() + 8);
        out.push_str(&svg[..range.start]);
        out.push_str("none");
        out.push_str(&svg[range.end..]);
        return Some(out);
    }
    let start = root.range().start;
    let rest = &svg[start..];
    if !rest.starts_with("<svg") {
        return None;
    }
    let next = rest.as_bytes().get(4).copied()?;
    if !(next.is_ascii_whitespace() || next == b'>' || next == b'/') {
        return None;
    }
    let mut out = String::with_capacity(svg.len() + 28);
    out.push_str(&svg[..start + 4]);
    out.push_str(" preserveAspectRatio=\"none\"");
    out.push_str(&svg[start + 4..]);
    Some(out)
}

/// pyro: wraps SVG shapes with `vector-effect: non-scaling-stroke` (attribute or inline `style`)
/// in `<g id="__pyro_nss_N">...</g>` for nested/standalone SVGs parsed directly by `usvg` (outside
/// `svg_css.rs`), so `anyrender_svg` strokes their screen-space path directly.
#[cfg(feature = "svg")]
fn wrap_non_scaling_stroke_elements(svg: &str) -> Option<String> {
    if !svg.contains("non-scaling-stroke") {
        return None;
    }
    let doc = usvg::roxmltree::Document::parse_with_options(
        svg,
        usvg::roxmltree::ParsingOptions { allow_dtd: true, ..Default::default() },
    )
    .ok()?;
    let mut ranges: Vec<std::ops::Range<usize>> = Vec::new();
    for node in doc.descendants().filter(|n| {
        n.is_element()
            && n.tag_name().namespace() == Some("http://www.w3.org/2000/svg")
            && matches!(
                n.tag_name().name(),
                "path" | "rect" | "circle" | "ellipse" | "line" | "polyline" | "polygon"
            )
    }) {
        let has_nss = node
            .attribute("vector-effect")
            .is_some_and(|v| v.split_ascii_whitespace().any(|t| t == "non-scaling-stroke"))
            || node.attribute("style").is_some_and(|s| s.contains("non-scaling-stroke"));
        if has_nss
            && !node
                .parent()
                .and_then(|p| p.attribute("id"))
                .is_some_and(|id| id.starts_with("__pyro_nss_"))
        {
            ranges.push(node.range());
        }
    }
    if ranges.is_empty() {
        return None;
    }
    ranges.sort_by_key(|r| r.start);
    let mut out = String::with_capacity(svg.len() + ranges.len() * 32);
    let mut pos = 0usize;
    for (i, r) in ranges.into_iter().enumerate() {
        if r.start < pos {
            continue;
        }
        use std::fmt::Write;
        out.push_str(&svg[pos..r.start]);
        let _ = write!(out, "<g id=\"__pyro_nss_{i}\">{}</g>", &svg[r.start..r.end]);
        pos = r.end;
    }
    out.push_str(&svg[pos..]);
    Some(out)
}

#[cfg(feature = "svg")]
fn bind_inline_svg_images(source: &[u8], fallback: usvg::Size, smil_time_s: f64) -> (Option<(String, String, Vec<(Arc<Vec<u8>>, usvg::Size)>)>, bool) {
    if !source.windows(18).any(|w| w.eq_ignore_ascii_case(b"data:image/svg+xml")) {
        return (None, false);
    }
    let Some(text) = std::str::from_utf8(source).ok() else {
        return (None, false);
    };
    let Some(doc) = usvg::roxmltree::Document::parse_with_options(
        text,
        usvg::roxmltree::ParsingOptions { allow_dtd: true, ..Default::default() },
    )
    .ok() else {
        return (None, false);
    };
    let root_size = svg_root_viewport_size(source).unwrap_or(fallback);
    let mut nonce = [0u8; 16];
    if getrandom::fill(&mut nonce).is_err() {
        return (None, false);
    }
    let prefix = format!("pyro-inline-svg-{:032x}:", u128::from_ne_bytes(nonce));
    let mut out = String::new();
    let mut pos = 0usize;
    let mut entries: Vec<(Arc<Vec<u8>>, usvg::Size)> = Vec::new();
    let mut any_smil = false;
    for node in doc.descendants().filter(|n| {
        n.is_element()
            && matches!(n.tag_name().namespace(), None | Some("http://www.w3.org/2000/svg"))
            && matches!(n.tag_name().name(), "image" | "feImage")
    }) {
        for href in node.attributes().filter(|a| {
            a.name() == "href" && matches!(a.namespace(), None | Some("http://www.w3.org/1999/xlink"))
        }) {
            let range = href.range_value();
            if range.start < pos {
                continue;
            }
            let Ok(url) = data_url::DataUrl::process(href.value()) else { continue };
            let mime = url.mime_type();
            if mime.type_ != "image" || mime.subtype != "svg+xml" {
                continue;
            }
            let Ok((mut decoded, _)) = url.decode_to_vec() else { continue };
            let w = node.attribute("width").and_then(|v| parse_svg_dim(v, root_size.width())).unwrap_or(root_size.width());
            let h = node.attribute("height").and_then(|v| parse_svg_dim(v, root_size.height())).unwrap_or(root_size.height());
            let size = usvg::Size::from_wh(w, h).unwrap_or(root_size);
            let is_html_inline = node.tag_name().namespace().is_none();
            if let Ok(svg_str) = std::str::from_utf8(&decoded) {
                let mut current = std::borrow::Cow::Borrowed(svg_str);
                let (smil_rewritten, has_smil) = crate::node::svg::eval_smil_sets_at_time(&current, smil_time_s);
                any_smil |= has_smil;
                if is_html_inline && !has_smil {
                    continue;
                }
                if let Some(rewritten) = smil_rewritten {
                    current = std::borrow::Cow::Owned(rewritten);
                }
                if let Some(rewritten) = resolve_svg_viewport_units(&current, size.width(), size.height()) {
                    current = std::borrow::Cow::Owned(rewritten);
                }
                if let Some(sized_svg) = inject_svg_viewport_size(&current, size.width(), size.height()) {
                    current = std::borrow::Cow::Owned(sized_svg);
                }
                if node.tag_name().name() == "image"
                    && !node
                        .attribute("preserveAspectRatio")
                        .is_some_and(|v| v.trim_start().starts_with("defer"))
                {
                    let stretch_size = if is_html_inline {
                        matches!(node.attribute("preserveAspectRatio").map(str::trim), Some("none"))
                    } else {
                        matches!(node.attribute("preserveAspectRatio").map(str::trim), None | Some("none"))
                    }
                    .then_some((f64::from(size.width()), f64::from(size.height())));
                    if let Some(rewritten) = set_svg_preserve_aspect_ratio_none(&current, stretch_size) {
                        current = std::borrow::Cow::Owned(rewritten);
                    }
                }
                if let Some(wrapped) = wrap_non_scaling_stroke_elements(&current) {
                    current = std::borrow::Cow::Owned(wrapped);
                }
                if let std::borrow::Cow::Owned(s) = current {
                    decoded = s.into_bytes();
                }
            } else if is_html_inline {
                continue;
            }
            out.push_str(&text[pos..range.start]);
            use std::fmt::Write;
            let _ = write!(out, "{prefix}{}", entries.len());
            pos = range.end;
            entries.push((Arc::new(decoded), size));
        }
    }
    if entries.is_empty() {
        return (None, any_smil);
    }
    out.push_str(&text[pos..]);
    (Some((out, prefix, entries)), any_smil)
}

#[cfg(feature = "svg")]
fn svg_data_kind(mime: &str, bytes: Arc<Vec<u8>>, options: &usvg::Options, page: &pyro_raster::PageRasters, owners: &std::sync::Mutex<Vec<Arc<SvgResource>>>, depth: usize) -> Option<usvg::ImageKind> {
    let nested = mime == "image/svg+xml" || (mime == "text/plain" && !matches!(image::guess_format(&bytes), Ok(image::ImageFormat::Png | image::ImageFormat::WebP | image::ImageFormat::Jpeg | image::ImageFormat::Gif)));
    if !nested { return usvg::ImageHrefResolver::default_data_resolver()(mime, bytes, options); }
    if depth >= 16 { return None; }
    let expanded;
    let source = if bytes.starts_with(&[0x1f, 0x8b]) {
        expanded = bounded_svgz(&bytes, page).ok()?;
        expanded.0.as_slice()
    } else { bytes.as_slice() };
    let _scratch = page.reserve(source.len().checked_mul(3)?).ok()?;
    let inline = bind_inline_rasters(source, page).ok()?;
    let after_rasters = inline.as_ref().map_or(source, |entry| entry.0.as_bytes());
    let (inline_svgs, _) = bind_inline_svg_images(after_rasters, options.default_size, 0.0);
    let nested_options = usvg::Options {
        fontdb: options.fontdb.clone(), dpi: options.dpi, font_family: options.font_family.clone(), font_size: options.font_size,
        languages: options.languages.clone(), shape_rendering: options.shape_rendering, text_rendering: options.text_rendering,
        image_rendering: options.image_rendering, default_size: options.default_size,
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_data: Box::new(|mime, bytes, opt| {
                let resource = Arc::new(SvgResource::new(bytes, false, page)?);
                let kind = svg_data_kind(mime, resource.bytes.clone(), opt, page, owners, depth + 1)?;
                if !matches!(kind, usvg::ImageKind::SVG(_)) { owners.lock().ok()?.push(resource); }
                Some(kind)
            }),
            resolve_string: Box::new(|href, opt| {
                if let Some((_, prefix, entries)) = inline_svgs.as_ref()
                    && let Some(index) = href.strip_prefix(prefix).and_then(|k| k.parse::<usize>().ok())
                    && let Some((bytes, size)) = entries.get(index)
                {
                    let mut sized = usvg::Options {
                        fontdb: opt.fontdb.clone(), dpi: opt.dpi, font_family: opt.font_family.clone(), font_size: opt.font_size,
                        languages: opt.languages.clone(), shape_rendering: opt.shape_rendering, text_rendering: opt.text_rendering,
                        image_rendering: opt.image_rendering, default_size: *size, ..Default::default()
                    };
                    sized.default_size = *size;
                    return svg_data_kind("image/svg+xml", bytes.clone(), &sized, page, owners, depth + 1);
                }
                let (_, prefix, handles, _) = inline.as_ref()?;
                let index = href.strip_prefix(prefix)?.parse::<usize>().ok()?;
                let (resource, kind) = handles.get(index)?;
                match kind {
                    Some(kind) => Some(kind(resource.bytes.clone())),
                    None => svg_data_kind("image/svg+xml", resource.bytes.clone(), opt, page, owners, depth + 1),
                }
            }),
        }, ..Default::default()
    };
    let text = inline_svgs.as_ref().map_or(after_rasters, |entry| entry.0.as_bytes());
    let env_resolved;
    let text = if text.windows(4).any(|w| w.eq_ignore_ascii_case(b"env(")) {
        if let Ok(s) = std::str::from_utf8(text) {
            if let Some(replaced) = resolve_svg_env_vars(s, &[]) {
                env_resolved = replaced.into_bytes();
                env_resolved.as_slice()
            } else {
                text
            }
        } else {
            text
        }
    } else {
        text
    };
    let checked = crate::svg_refs::break_reference_cycles(text);
    let checked_str = std::str::from_utf8(&checked).ok()?;
    let wrapped = wrap_non_scaling_stroke_elements(checked_str);
    let tree = usvg::Tree::from_str(wrapped.as_deref().unwrap_or(checked_str), &nested_options).ok()?;
    drop(nested_options);
    if let Some((_, _, handles, _)) = inline { owners.lock().ok()?.extend(handles.into_iter().map(|entry| entry.0)); }
    Some(usvg::ImageKind::SVG(tree))
}

/// `data:` URLs with `svgView(...)` fragments on `<image>` / `<feImage>` cannot be handled
/// by usvg's `resolve_data` (which receives the decoded bytes without the fragment), so we
/// rewrite them into synthetic `pyro-inline-*` hrefs with the fragment already applied.
#[cfg(feature = "svg")]
fn bind_inline_rasters(source: &[u8], page: &pyro_raster::PageRasters) -> Result<Option<(String, String, Vec<(Arc<SvgResource>, Option<RasterConstructor>)>, pyro_raster::Reservation)>, usvg::Error> {
    if !source.windows(5).any(|v| v.eq_ignore_ascii_case(b"data:")) { return Ok(None); }
    let text = std::str::from_utf8(source).map_err(|_| usvg::Error::NotAnUtf8Str)?;
    let doc = usvg::roxmltree::Document::parse_with_options(text, usvg::roxmltree::ParsingOptions { allow_dtd: true, ..Default::default() })?;
    let mut prefix = [0; 16];
    getrandom::fill(&mut prefix).map_err(|_| usvg::Error::ElementsLimitReached)?;
    let prefix = format!("pyro-inline-{:032x}:", u128::from_ne_bytes(prefix));
    let mut output = String::new();
    let mut pos = 0;
    let mut handles = Vec::new();
    let mut output_charge = None;
    for node in doc.descendants().filter(|node| node.is_element() && matches!(node.tag_name().namespace(), None | Some("http://www.w3.org/2000/svg")) && matches!(node.tag_name().name(), "image" | "feImage")) {
        for href in node.attributes().filter(|attr| attr.name() == "href" && matches!(attr.namespace(), None | Some("http://www.w3.org/1999/xlink"))) {
            let range = href.range_value();
            if range.start < pos || range.len() < prefix.len() + 20 { continue; }
            let raw_href = href.value();
            let (base_href, fragment) = match raw_href.split_once('#') {
                Some((b, f)) if !f.is_empty() => (b, Some(f)),
                _ => (raw_href, None),
            };
            let Ok(url) = data_url::DataUrl::process(base_href) else { continue };
            let mime = url.mime_type();
            let is_raster = mime.type_ == "image" && matches!(mime.subtype.as_str(), "png" | "jpeg" | "jpg" | "webp" | "gif");
            let is_svg = mime.type_ == "image" && mime.subtype == "svg+xml";
            let is_svg_view = is_svg && fragment.is_some_and(crate::node::svg::is_svg_view_fragment);
            let is_fe_image_svg = is_svg && node.tag_name().name() == "feImage";
            if !is_raster && !is_svg_view && !is_fe_image_svg { continue; }
            if output_charge.is_none() {
                output_charge = Some(page.reserve(text.len()).map_err(|_| usvg::Error::ElementsLimitReached)?);
                output.try_reserve_exact(text.len()).map_err(|_| usvg::Error::ElementsLimitReached)?;
            }
            output.push_str(&text[pos..range.start]);
            pos = range.end;
            let mut length = 0usize;
            if url.decode(|chunk| { length = length.checked_add(chunk.len()).ok_or(())?; Ok::<_, ()>(()) }).is_err() { continue; }
            let Ok(charge) = page.reserve(length) else { continue };
            let mut bytes = Vec::new();
            if bytes.try_reserve_exact(length).is_err() { continue; }
            if url.decode(|chunk| { bytes.extend_from_slice(chunk); Ok::<_, ()>(()) }).is_err() { continue; }
            if is_svg_view || is_fe_image_svg {
                if let Ok(svg_text) = std::str::from_utf8(&bytes) {
                    let viewed = if is_svg_view {
                        fragment.and_then(|f| crate::node::svg::with_svg_view(svg_text, f))
                    } else {
                        None
                    };
                    let base_svg = viewed.as_deref().unwrap_or(svg_text);
                    if is_fe_image_svg {
                        // Filter Effects / SVG 2: feImage ignores the referenced SVG root's preserveAspectRatio.
                        if let Some(updated) = crate::node::svg::with_root_attrs(base_svg, &[("preserveAspectRatio", "none".to_string())]) {
                            bytes = updated.into_bytes();
                        } else if let Some(v) = viewed {
                            bytes = v.into_bytes();
                        }
                    } else if let Some(v) = viewed {
                        bytes = v.into_bytes();
                    }
                }
            }
            let kind: Option<RasterConstructor> = if is_svg_view || is_fe_image_svg {
                None
            } else {
                Some(match mime.subtype.as_str() {
                    "png" => usvg::ImageKind::PNG, "webp" => usvg::ImageKind::WEBP, "gif" => usvg::ImageKind::GIF, _ => usvg::ImageKind::JPEG,
                })
            };
            use std::fmt::Write;
            drop(charge);
            let Some(resource) = SvgResource::new(bytes, false, page) else { continue };
            write!(output, "{prefix}{}", handles.len()).unwrap();
            handles.push((Arc::new(resource), kind));
        }
    }
    let Some(charge) = output_charge else { return Ok(None) };
    output.push_str(&text[pos..]);
    Ok(Some((output, prefix, handles, charge)))
}

#[cfg(feature = "svg")]
pub fn prepare_sprite(source: SvgResource, page: &pyro_raster::PageRasters) -> Option<SvgResource> {
    let Some((text, prefix, handles, temporary)) = bind_inline_rasters(&source.bytes, page).ok()? else { return Some(source) };
    drop(source);
    let bytes: Box<str> = text.into_boxed_str();
    drop(temporary);
    let mut prepared = SvgResource::new(String::from(bytes).into_bytes(), false, page)?;
    prepared.bindings = handles.into_iter().enumerate().map(|(index, (image, _))| (format!("{prefix}{index}"), image)).collect();
    Some(prepared)
}

#[cfg(feature = "svg")]
/// pyro: encodes link parameters into an XML attribute-safe string (`percent(name)=percent(val)&...`).
pub fn encode_pyro_link_params(params: &style::values::computed::LinkParameters) -> String {
    use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
    params
        .0
        .iter()
        .map(|p| {
            format!(
                "{}={}",
                utf8_percent_encode(&p.name.0.to_string(), NON_ALPHANUMERIC),
                utf8_percent_encode(&p.value.0, NON_ALPHANUMERIC),
            )
        })
        .collect::<Vec<_>>()
        .join("&")
}

#[cfg(feature = "svg")]
fn decode_pyro_link_params(encoded: &str) -> Vec<(String, String)> {
    encoded
        .split('&')
        .filter_map(|pair| {
            let (k, v) = pair.split_once('=')?;
            let name = percent_encoding::percent_decode_str(k).decode_utf8().ok()?.into_owned();
            let val = percent_encoding::percent_decode_str(v).decode_utf8().ok()?.into_owned();
            name.starts_with("--").then_some((name, val))
        })
        .collect()
}

#[cfg(feature = "svg")]
/// pyro: splits a URL fragment at `:~:`, returning `(element_fragment, directive_params)`.
pub fn parse_fragment_directive_params(fragment: &str) -> (Option<&str>, Vec<(String, String)>) {
    let Some((before, directive)) = fragment.split_once(":~:") else {
        return (Some(fragment), Vec::new());
    };
    let element_fragment = (!before.is_empty()).then_some(before);
    let mut params = Vec::new();
    for part in directive.split('&') {
        let decoded = percent_encoding::percent_decode_str(part).decode_utf8_lossy();
        let trimmed = decoded.trim();
        let Some(inner) = trimmed
            .strip_prefix("param(")
            .and_then(|s| s.strip_suffix(')'))
        else {
            continue;
        };
        if let Some((name, val)) = parse_fragment_param_inner(inner) {
            params.push((name, val));
        }
    }
    (element_fragment, params)
}

#[cfg(feature = "svg")]
fn parse_fragment_param_inner(inner: &str) -> Option<(String, String)> {
    let trimmed = inner.trim();
    if !trimmed.starts_with("--") {
        return None;
    }
    // Find first top-level ':' or ',' outside parentheses/quotes.
    let mut depth = 0usize;
    let mut quote: Option<u8> = None;
    let mut sep_idx = None;
    let bytes = trimmed.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if let Some(q) = quote {
            if b == q && (i == 0 || bytes[i - 1] != b'\\') {
                quote = None;
            }
            continue;
        }
        match b {
            b'"' | b'\'' => quote = Some(b),
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth = depth.saturating_sub(1),
            b':' | b',' if depth == 0 => {
                sep_idx = Some(i);
                break;
            }
            _ => {}
        }
    }
    let sep = sep_idx?;
    let head = trimmed[..sep].trim();
    let val = trimmed[sep + 1..].trim();
    // head may be `--name` or `--name <type>`
    let name = head.split_whitespace().next()?;
    if !name.starts_with("--") {
        return None;
    }
    Some((name.to_string(), val.to_string()))
}

#[cfg(feature = "svg")]
/// pyro: resolves CSS `env(--name[, fallback])` expressions in SVG source using `params`
/// (last matching entry wins), falling back to `fallback` when present.
pub(crate) fn resolve_svg_env_vars(input: &str, params: &[(&str, &str)]) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let mut changed = false;
    while i < bytes.len() {
        if i + 4 <= bytes.len()
            && bytes[i..i + 4].eq_ignore_ascii_case(b"env(")
            && (i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'-' || bytes[i - 1] == b'_'))
        {
            let start = i + 4;
            let mut depth = 1usize;
            let mut j = start;
            let mut comma = None;
            while j < bytes.len() && depth > 0 {
                match bytes[j] {
                    b'(' => depth += 1,
                    b')' => depth -= 1,
                    b',' if depth == 1 && comma.is_none() => comma = Some(j),
                    _ => {}
                }
                if depth > 0 {
                    j += 1;
                }
            }
            if depth == 0 {
                let ident_end = comma.unwrap_or(j);
                let ident = input[start..ident_end].trim();
                if ident.starts_with("--") {
                    if let Some((_, val)) = params.iter().rev().find(|(k, _)| *k == ident) {
                        if val.eq_ignore_ascii_case("currentcolor") {
                            // usvg matches `currentColor` case-sensitively.
                            out.push_str("currentColor");
                        } else {
                            out.push_str(val);
                        }
                        i = j + 1;
                        changed = true;
                        continue;
                    } else if let Some(c) = comma {
                        let fallback = input[c + 1..j].trim();
                        if let Some(resolved_fb) = resolve_svg_env_vars(fallback, params) {
                            out.push_str(&resolved_fb);
                        } else if fallback.eq_ignore_ascii_case("currentcolor") {
                            out.push_str("currentColor");
                        } else {
                            out.push_str(fallback);
                        }
                        i = j + 1;
                        changed = true;
                        continue;
                    }
                }
            }
        }
        let ch = input[i..].chars().next()?;
        out.push(ch);
        i += ch.len_utf8();
    }
    changed.then_some(out)
}

#[cfg(feature = "svg")]
/// pyro: resolves `<image>` / `<feImage>` elements that carry `pyro-link-params` or `:~:param(...)`
/// into synthetic `pyro-param-*` SVG resources with `env()` substituted.
fn bind_param_svg_images(
    source: &[u8],
    resources: Option<&SvgResources>,
    inline_handles: Option<&[(Arc<SvgResource>, Option<RasterConstructor>)]>,
    inline_prefix: Option<&str>,
    page: &pyro_raster::PageRasters,
) -> Result<Option<(String, String, Vec<Arc<SvgResource>>)>, usvg::Error> {
    if !source.windows(16).any(|w| w == b"pyro-link-params")
        && !source.windows(9).any(|w| w == b":~:param(")
    {
        return Ok(None);
    }
    let text = std::str::from_utf8(source).map_err(|_| usvg::Error::NotAnUtf8Str)?;
    let doc = usvg::roxmltree::Document::parse_with_options(
        text,
        usvg::roxmltree::ParsingOptions { allow_dtd: true, ..Default::default() },
    )?;
    let mut prefix_bytes = [0; 16];
    getrandom::fill(&mut prefix_bytes).map_err(|_| usvg::Error::ElementsLimitReached)?;
    let prefix = format!("pyro-param-{:032x}:", u128::from_ne_bytes(prefix_bytes));
    let mut output = String::new();
    let mut pos = 0;
    let mut handles = Vec::new();
    let mut any = false;
    for node in doc.descendants().filter(|n| {
        n.is_element()
            && matches!(n.tag_name().namespace(), None | Some("http://www.w3.org/2000/svg"))
            && matches!(n.tag_name().name(), "image" | "feImage")
    }) {
        let Some(href_attr) = node.attributes().find(|a| {
            a.name() == "href" && matches!(a.namespace(), None | Some("http://www.w3.org/1999/xlink"))
        }) else {
            continue;
        };
        let elem_params = node
            .attribute("pyro-link-params")
            .map(decode_pyro_link_params)
            .unwrap_or_default();
        let raw_href = href_attr.value();
        let (base_url, frag_params) = match raw_href.split_once('#') {
            Some((b, f)) => {
                let (ef, fp) = parse_fragment_directive_params(f);
                let _ = ef;
                (b, fp)
            }
            None => (raw_href, Vec::new()),
        };
        if elem_params.is_empty() && frag_params.is_empty() {
            continue;
        }
        let range = href_attr.range_value();
        if range.start < pos {
            continue;
        }
        // Obtain raw bytes for the referenced SVG.
        let bytes: Option<Vec<u8>> = if let (Some(ip), Some(ih)) = (inline_prefix, inline_handles)
            && let Some(key) = raw_href.strip_prefix(ip)
            && let Ok(idx) = key.parse::<usize>()
        {
            ih.get(idx).map(|(r, _)| r.bytes.to_vec())
        } else if let Ok(data_url) = data_url::DataUrl::process(base_url) {
            let mime = data_url.mime_type();
            if mime.type_ == "image" && mime.subtype == "svg+xml" {
                let mut buf = Vec::new();
                if data_url.decode(|chunk| { buf.extend_from_slice(chunk); Ok::<_, ()>(()) }).is_ok() {
                    Some(buf)
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            let lookup = raw_href.strip_prefix("pyro-unoriented:").unwrap_or(raw_href);
            resources
                .and_then(|map| map.read().ok())
                .and_then(|map| map.get(lookup).or_else(|| map.get(base_url)).cloned())
                .map(|r| r.bytes.to_vec())
        };
        let Some(bytes) = bytes else {
            continue;
        };
        let Ok(svg_text) = std::str::from_utf8(&bytes) else {
            continue;
        };
        let mut merged: Vec<(&str, &str)> = Vec::with_capacity(elem_params.len() + frag_params.len());
        for (k, v) in &elem_params {
            merged.push((k.as_str(), v.as_str()));
        }
        for (k, v) in &frag_params {
            merged.push((k.as_str(), v.as_str()));
        }
        let resolved = resolve_svg_env_vars(svg_text, &merged);
        let base_svg = resolved.as_deref().unwrap_or(svg_text);
        let final_bytes = if node.tag_name().name() == "feImage" {
            crate::node::svg::with_root_attrs(base_svg, &[("preserveAspectRatio", "none".to_string())])
                .map(String::into_bytes)
                .unwrap_or_else(|| base_svg.as_bytes().to_vec())
        } else {
            base_svg.as_bytes().to_vec()
        };
        let Some(resource) = SvgResource::new(final_bytes, false, page) else {
            continue;
        };
        if !any {
            output.reserve(text.len());
            any = true;
        }
        output.push_str(&text[pos..range.start]);
        pos = range.end;
        use std::fmt::Write;
        write!(output, "{prefix}{}", handles.len()).unwrap();
        handles.push(Arc::new(resource));
    }
    if !any {
        return Ok(None);
    }
    output.push_str(&text[pos..]);
    Ok(Some((output, prefix, handles)))
}

pub fn parse_svg_resources(source: &[u8], resources: Option<&SvgResources>, page: &pyro_raster::PageRasters) -> Result<crate::node::SvgImageData, usvg::Error> {
    parse_svg_resources_full(source, resources, page, &[], None)
}

pub fn parse_svg_resources_at_time(source: &[u8], resources: Option<&SvgResources>, page: &pyro_raster::PageRasters, time_s: f64) -> Result<crate::node::SvgImageData, usvg::Error> {
    parse_svg_resources_full(source, resources, page, &[], Some(time_s))
}

pub fn parse_svg_resources_with_params(source: &[u8], resources: Option<&SvgResources>, page: &pyro_raster::PageRasters, params: &[(&str, &str)]) -> Result<crate::node::SvgImageData, usvg::Error> {
    parse_svg_resources_full(source, resources, page, params, None)
}

fn parse_svg_resources_full(source: &[u8], resources: Option<&SvgResources>, page: &pyro_raster::PageRasters, params: &[(&str, &str)], smil_time_s: Option<f64>) -> Result<crate::node::SvgImageData, usvg::Error> {
    let expanded;
    let source = if source.starts_with(&[0x1f, 0x8b]) {
        expanded = bounded_svgz(source, page)?;
        expanded.0.as_slice()
    } else { source };
    // pyro: parsed images by their source. An inline <svg> is
    // parsed from a snapshot of its subtree each time its box is built, and
    // pages that clone content (a header logo on every printed page) build
    // the same one again and again; the parse depends on the source alone.
    std::thread_local! {
        static PARSED: std::cell::RefCell<std::collections::HashMap<[u8; 32], (std::sync::Weak<crate::node::SvgTree>, crate::node::SvgIntrinsicDimensions, u64)>> =
            Default::default();
    }
    const MAX_ENTRIES: usize = 256;
    // pyro: parsed with the fonts loaded so far (a web font loaded since changes the text).
    let (base_fontdb, generation) = svg_font_db();
    let local_fontdb = load_svg_style_fonts(source, &base_fontdb);
    let stripped_fonts = if local_fontdb.is_some() {
        strip_svg_font_face_rules(source)
    } else {
        None
    };
    let source = stripped_fonts.as_deref().unwrap_or(source);
    let expanded_fonts = expand_svg_font_shorthand(source);
    let source = expanded_fonts.as_deref().unwrap_or(source);
    let rewritten_p3 = pyro_raster::rewrite_svg_display_p3(source, true);
    let source = rewritten_p3.as_deref().unwrap_or(source);
    let fontdb = local_fontdb.clone().unwrap_or(base_fontdb);
    let resources = resources.filter(|map| !map.read().unwrap().is_empty());
    let cacheable = smil_time_s.is_none() && params.is_empty() && local_fontdb.is_none() && resources.is_none() && source.len() <= 65536 && !source.windows(5).any(|text| text.eq_ignore_ascii_case(b"data:")) && !source.starts_with(&[0x1f, 0x8b]);
    use sha2::Digest;
    let cache_key = cacheable.then(|| <[u8; 32]>::from(sha2::Sha256::digest(source)));
    if let Some(key) = &cache_key && let Some((tree, intrinsic_dimensions)) = PARSED.with(|parsed| {
        let parsed = parsed.borrow();
        let (tree, dimensions, at) = parsed.get(key)?;
        let tree = tree.upgrade()?;
        (*at == generation && tree.page.same_page(page)).then_some((tree, *dimensions))
    }) {
        return Ok(crate::node::SvgImageData { tree, intrinsic_dimensions, resources: None, inline_source: None, source: None, foreign_source: None, fragment_params: Vec::new(), viewport_dependent: false, density: 1.0, has_smil_images: false });
    }
    let external_images = std::sync::Mutex::new(Vec::new());
    let embedded = std::sync::Mutex::new(Vec::new());
    let _scratch = page.reserve(source.len().checked_mul(3).ok_or(usvg::Error::ElementsLimitReached)?).map_err(|_| usvg::Error::ElementsLimitReached)?;
    let env_resolved;
    let source = if source.windows(4).any(|w| w.eq_ignore_ascii_case(b"env(")) {
        if let Ok(text) = std::str::from_utf8(source) {
            if let Some(replaced) = resolve_svg_env_vars(text, params) {
                env_resolved = replaced.into_bytes();
                env_resolved.as_slice()
            } else {
                source
            }
        } else {
            source
        }
    } else {
        source
    };
    let inline = bind_inline_rasters(source, page)?;
    let default_size = svg_root_viewport_size(source).unwrap_or(usvg::Options::default().default_size);
    let after_rasters = inline.as_ref().map_or(source, |entry| entry.0.as_bytes());
    let param_svgs = bind_param_svg_images(
        after_rasters,
        resources,
        inline.as_ref().map(|entry| entry.2.as_slice()),
        inline.as_ref().map(|entry| entry.1.as_str()),
        page,
    )?;
    let after_params = param_svgs.as_ref().map_or(after_rasters, |entry| entry.0.as_bytes());
    let (inline_svgs, has_smil_images) = bind_inline_svg_images(after_params, default_size, smil_time_s.unwrap_or(0.0));
    let options = usvg::Options {
        fontdb,
        default_size,
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_data: Box::new(|mime, bytes, options| {
                let charge = page.reserve(bytes.capacity()).ok()?;
                let kind = svg_data_kind(mime, bytes, options, page, &external_images, 0)?;
                if !matches!(kind, usvg::ImageKind::SVG(_)) {
                    embedded.lock().ok()?.push(charge);
                }
                Some(kind)
            }),
            resolve_string: Box::new(|href, options| {
                if let Some((_, prefix, handles)) = &param_svgs
                    && let Some(key) = href.strip_prefix(prefix.as_str())
                    && let Some(resource) = key.parse::<usize>().ok().and_then(|idx| handles.get(idx))
                {
                    return svg_data_kind("image/svg+xml", resource.bytes.clone(), options, page, &external_images, 0);
                }
                if let Some((_, prefix, entries)) = &inline_svgs
                    && let Some(key) = href.strip_prefix(prefix.as_str())
                    && let Some((bytes, size)) = entries.get(key.parse::<usize>().ok()?)
                {
                    let sized = usvg::Options {
                        fontdb: options.fontdb.clone(), dpi: options.dpi, font_family: options.font_family.clone(), font_size: options.font_size,
                        languages: options.languages.clone(), shape_rendering: options.shape_rendering, text_rendering: options.text_rendering,
                        image_rendering: options.image_rendering, default_size: *size, ..Default::default()
                    };
                    return svg_data_kind("image/svg+xml", bytes.clone(), &sized, page, &external_images, 0);
                }
                if let Some((_, prefix, handles, _)) = &inline && let Some(key) = href.strip_prefix(prefix.as_str()) {
                    let (resource, kind) = handles.get(key.parse::<usize>().ok()?)?;
                    return match kind {
                        Some(kind) => Some(kind(resource.bytes.clone())),
                        None => svg_data_kind("image/svg+xml", resource.bytes.clone(), options, page, &external_images, 0),
                    };
                }
                let raw = href.strip_prefix("pyro-unoriented:");
                let resource = resources?.read().ok()?.get(raw.unwrap_or(href))?.clone();
                let mut used = external_images.lock().ok()?;
                if !used.iter().any(|image| Arc::ptr_eq(image, &resource)) { used.push(resource.clone()); }
                drop(used);
                if resource.bytes.starts_with(&[255, 216]) {
                    let (width, height, orientation) = pyro_raster::jpeg_geometry(&resource.bytes).ok()?;
                    let (dx, dy) = pyro_raster::jpeg_exif_density(&resource.bytes);
                    if orientation != 1 || dx != 1.0 || dy != 1.0 {
                        let stored = raw.is_some() && !resource.opaque;
                        let swapped = !stored && (5..=8).contains(&orientation);
                        let (disp_w, disp_h) = if swapped { (height, width) } else { (width, height) };
                        let (dx, dy) = if stored && (5..=8).contains(&orientation) { (dy, dx) } else { (dx, dy) };
                        let (outer_width, outer_height) = (disp_w as f32 / dx, disp_h as f32 / dy);
                        let matrix = if stored { pyro_raster::unturn(orientation, width, height) } else { [1., 0., 0., 1., 0., 0.] };
                        let [a, b, c, d, x, y] = matrix;
                        let wrapper = format!(
                            r#"<svg xmlns="http://www.w3.org/2000/svg" width="{outer_width}" height="{outer_height}" viewBox="0 0 {disp_w} {disp_h}" preserveAspectRatio="none"><image href="resource" width="{width}" height="{height}" transform="matrix({a} {b} {c} {d} {x} {y})"/></svg>"#
                        );
                        let inner = usvg::Options { image_href_resolver: usvg::ImageHrefResolver {
                            resolve_string: Box::new(|_, _| Some(usvg::ImageKind::JPEG(resource.bytes.clone()))), ..Default::default()
                        }, ..Default::default() };
                        return Some(usvg::ImageKind::SVG(usvg::Tree::from_str(&wrapper, &inner).ok()?));
                    }
                }
                let kind = svg_data_kind("text/plain", resource.bytes.clone(), options, page, &external_images, 0)?;
                if let Some(dpr) = resource.content_dpr.filter(|d| (*d - 1.0).abs() > f32::EPSILON) {
                    if let Ok(raster) = page.decode(&resource.bytes) {
                        let (w, h) = (raster.width as f32 / dpr, raster.height as f32 / dpr);
                        let wrapper = format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}"><image href="resource" width="{w}" height="{h}" preserveAspectRatio="none"/></svg>"#);
                        let inner_kind = std::sync::Mutex::new(Some(kind));
                        let inner = usvg::Options { image_href_resolver: usvg::ImageHrefResolver {
                            resolve_string: Box::new(move |_, _| inner_kind.lock().ok()?.take()), ..Default::default()
                        }, ..Default::default() };
                        return Some(usvg::ImageKind::SVG(usvg::Tree::from_str(&wrapper, &inner).ok()?));
                    }
                }
                Some(kind)
            }),
        },
        ..Default::default()
    };
    // pyro: a reference cycle usvg would follow without end (`crate::svg_refs`).
    let checked = crate::svg_refs::break_reference_cycles(inline_svgs.as_ref().map_or(after_params, |entry| entry.0.as_bytes()));
    // pyro: `feConvolveMatrix divisor="0"` is its default, as in Chromium (`crate::svg_refs`).
    let defaulted = crate::svg_refs::default_zero_divisors(&checked);
    let defaulted = defaulted.as_deref().unwrap_or(&checked);
    // pyro: `light-dark()` is its light colour; an element whose used colour scheme is dark draws
    // [`crate::node::SvgImageData::for_color_scheme`].
    // pyro: its `prefers-color-scheme` media blocks for the light scheme, and `:root`
    // (`crate::svg_refs::resolve_scheme_media`).
    let media = crate::svg_refs::resolve_scheme_media(defaulted, false);
    let defaulted = media.as_deref().unwrap_or(defaulted);
    let schemed = crate::svg_refs::resolve_light_dark(defaulted, false);
    let final_bytes = schemed.as_deref().unwrap_or(defaulted);
    let wrapped_nss = std::str::from_utf8(final_bytes)
        .ok()
        .and_then(wrap_non_scaling_stroke_elements);
    let mut svg = crate::node::SvgImageData::from_xml_bytes(
        wrapped_nss.as_deref().map_or(final_bytes, str::as_bytes),
        &options,
        page,
    )?;
    drop(options);
    let tree = Arc::get_mut(&mut svg.tree).unwrap();
    tree.external_images = external_images.into_inner().unwrap();
    if let Some((_, _, handles, _)) = inline { tree.external_images.extend(handles.into_iter().map(|(resource, _)| resource)); }
    tree.embedded = embedded.into_inner().unwrap();
    tree.page = page.clone();
    svg.resources = resources.map(std::sync::Arc::downgrade);
    svg.has_smil_images = has_smil_images;
    let Some(key) = cache_key.filter(|_| !has_smil_images && svg.tree.embedded.is_empty()) else { return Ok(svg) };
    PARSED.with(|p| {
        let mut p = p.borrow_mut();
        if p.len() >= MAX_ENTRIES {
            p.clear();
        }
        p.insert(key, (Arc::downgrade(&svg.tree), svg.intrinsic_dimensions, generation));
    });
    Ok(svg)
}

pub trait ToColorColor {
    /// Converts a color into the `AlphaColor<Srgb>` type from the `color` crate
    fn as_color_color(&self) -> Color;
}
impl ToColorColor for AbsoluteColor {
    fn as_color_color(&self) -> Color {
        Color::new(
            *self
                .to_color_space(style::color::ColorSpace::Srgb)
                .raw_components(),
        )
    }
}

#[cfg(all(test, feature = "svg"))]
mod svg_tests {
    use super::parse_svg_image;

    #[test]
    fn svg_without_xmlns_parses() {
        let src = br#"<svg viewBox="0 0 24 24"><path d="M0 0h24v24H0z"/></svg>"#;
        let svg = parse_svg_image(src).unwrap();
        assert!(!svg.tree.root().children().is_empty());
    }

    #[test]
    fn missing_height_is_computed_from_width_and_viewbox_ratio() {
        let src = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100" width="200"><rect width="100%" height="100%" fill="green"/></svg>"#;
        let svg = parse_svg_image(src).unwrap();
        assert_eq!(svg.intrinsic_width(), Some(200.0));
        assert_eq!(svg.intrinsic_height(), None);
        assert_eq!(svg.viewbox_aspect_ratio(), Some(1.0));
        assert_eq!(svg.tree.size().width(), 200.0);
        assert_eq!(svg.intrinsic_size(), (200.0, 200.0));
    }

    #[test]
    fn viewbox_only_has_no_intrinsic_dimensions() {
        let src = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 485 58"></svg>"#;
        let svg = parse_svg_image(src).unwrap();
        assert_eq!(svg.intrinsic_width(), None);
        assert_eq!(svg.intrinsic_height(), None);
        // The aspect ratio is still available from the viewBox.
        assert!((svg.aspect_ratio() - (485.0 / 58.0)).abs() < 1e-3);
    }

    #[test]
    fn absolute_dimensions_are_intrinsic() {
        let src = br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="16" viewBox="0 0 48 32"></svg>"#;
        let svg = parse_svg_image(src).unwrap();
        assert_eq!(svg.intrinsic_width(), Some(24.0));
        assert_eq!(svg.intrinsic_height(), Some(16.0));
    }

    #[test]
    fn percentage_dimensions_are_not_intrinsic() {
        let src = br#"<svg xmlns="http://www.w3.org/2000/svg" width="100%" height="50%" viewBox="0 0 200 100"></svg>"#;
        let svg = parse_svg_image(src).unwrap();
        assert_eq!(svg.intrinsic_width(), None);
        assert_eq!(svg.intrinsic_height(), None);
    }

    #[test]
    fn unit_lengths_are_intrinsic() {
        let src = br#"<svg xmlns="http://www.w3.org/2000/svg" width="24px" height="1.5em" viewBox="0 0 48 32"></svg>"#;
        let svg = parse_svg_image(src).unwrap();
        assert!(svg.intrinsic_width().is_some());
        assert!(svg.intrinsic_height().is_some());
    }

    #[test]
    fn non_numeric_dimensions_are_not_intrinsic() {
        let src = br#"<svg xmlns="http://www.w3.org/2000/svg" width="auto" height="foo" viewBox="0 0 200 100"></svg>"#;
        let svg = parse_svg_image(src).unwrap();
        assert_eq!(svg.intrinsic_width(), None);
        assert_eq!(svg.intrinsic_height(), None);
    }
}

/// Creates an markup5ever::QualName.
/// Given a local name and an optional namespace
#[macro_export]
macro_rules! qual_name {
    ($local:tt $(, $ns:ident)?) => {
        $crate::QualName {
            prefix: None,
            ns: $crate::ns!($($ns)?),
            local: $crate::local_name!($local),
        }
    };
}

/// pyro: the font a downloaded (or `data:`) font file becomes,
/// one per distinct file on this thread. Documents that load the same web
/// font then register the same blob (same id), so shaping caches keyed by
/// the font's blob id serve every document; each document still registers
/// it in its own font collection. Bounded at 64 files.
///
/// A file is one blob per `@font-face` family name it is loaded under: a run's
/// font then tells which family drew it (`@font-palette-values` rules apply
/// to the fonts of the families they name).
pub(crate) fn intern_font_blob(
    bytes: blitz_traits::net::Bytes,
    family: Option<&str>,
) -> linebender_resource_handle::Blob<u8> {
    use std::hash::{Hash, Hasher};
    std::thread_local! {
        static FONTS: std::cell::RefCell<std::collections::HashMap<u64, Vec<(Option<String>, linebender_resource_handle::Blob<u8>)>>> =
            Default::default();
    }
    const MAX_FILES: usize = 64;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut h);
    family.hash(&mut h);
    let key = h.finish();
    FONTS.with(|fonts| {
        let mut fonts = fonts.borrow_mut();
        if let Some((_, blob)) = fonts
            .get(&key)
            .and_then(|v| v.iter().find(|(f, b)| f.as_deref() == family && b.data() == &bytes[..]))
        {
            return blob.clone();
        }
        if fonts.values().map(Vec::len).sum::<usize>() >= MAX_FILES {
            fonts.clear();
        }
        let blob = linebender_resource_handle::Blob::new(Arc::new(bytes));
        fonts.entry(key).or_default().push((family.map(str::to_owned), blob.clone()));
        blob
    })
}

thread_local! {
    /// The Stylo lock of this thread's documents (see `thread_style_lock`).
    static STYLE_LOCK: style::shared_lock::SharedRwLock = style::shared_lock::SharedRwLock::new();
    /// Parsed author sheets by text hash: (text, base URL, sheet).
    static SHEETS: std::cell::RefCell<std::collections::HashMap<u64, Vec<(std::sync::Arc<str>, String, style::stylesheets::DocumentStyleSheet)>>> =
        Default::default();
}

/// pyro: the Stylo lock every document of this thread uses, so
/// their sheets and rules can be shared (documents of a thread never style
/// concurrently).
pub(crate) fn thread_style_lock() -> style::shared_lock::SharedRwLock {
    STYLE_LOCK.with(|l| l.clone())
}

fn sheet_key(css: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::hash::DefaultHasher::new();
    css.hash(&mut h);
    h.finish()
}

/// pyro: the sheet parsed earlier on this thread for `css` with
/// base URL `url`, if any.
pub(crate) fn shared_sheet(css: &str, url: &str) -> Option<style::stylesheets::DocumentStyleSheet> {
    let key = sheet_key(css);
    SHEETS.with(|s| {
        s.borrow()
            .get(&key)?
            .iter()
            .find(|(text, base, _)| &**text == css && base == url)
            .map(|(_, _, sheet)| sheet.clone())
    })
}

/// pyro: keeps `sheet` (parsed from `css` with base URL `url`) for
/// later documents; bounded at 64 sheets and 32 MB of text.
pub(crate) fn share_sheet(css: &str, url: &str, sheet: &style::stylesheets::DocumentStyleSheet) {
    const MAX_SHEETS: usize = 64;
    const MAX_BYTES: usize = 32 << 20;
    SHEETS.with(|s| {
        let mut s = s.borrow_mut();
        let (count, bytes) = s.values().flatten().fold((0, 0), |(n, b), (t, _, _)| (n + 1, b + t.len()));
        if count >= MAX_SHEETS || bytes + css.len() > MAX_BYTES {
            s.clear();
        }
        s.entry(sheet_key(css)).or_default().push((css.into(), url.to_owned(), sheet.clone()));
    });
}

#[cfg(test)]
std::thread_local! {
    /// pyro: (tests) how many boxes `Node::hit_inner` was asked about on this thread.
    pub(crate) static HIT_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// pyro: (tests) the child-list steps `Node::hit_inner` takes (lookups, and the entries of the
    /// item sets it makes).
    pub(crate) static HIT_STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// pyro: (tests) the ancestors `inline_span_positioned_chain` (and `painted_ancestor`) visit.
    pub(crate) static CHAIN_STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// pyro: (tests) the sibling-list entries comparisons of tree order searched
    /// (`precedes_in_tree_order`), and the nodes numbered for tree order (`tree_order_indices`).
    pub(crate) static TREE_ORDER_COMPARISONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static TREE_ORDER_WALKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
