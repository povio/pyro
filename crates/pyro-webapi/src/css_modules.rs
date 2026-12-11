//! Declarative `shadowrootadoptedstylesheets` and CSS module sheet registry.
//!
//! Resolves `shadowrootadoptedstylesheets` token lists against the document's import maps and base
//! URL, adopts cached or `data:` CSS module sheets synchronously, and installs per-shadow-root
//! empty placeholder sheets for pending HTTP(S) CSS module fetches that are replaced in place
//! (keeping object identity across completed modules) when the fetch settles.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use pyro_dom::NodeId;
use pyro_js::Scope;

use crate::css::{adopt, constructed_wrapper, define_adopted_index, Constructed, ADOPTED_TARGET};
use crate::page::PageDom;

pub fn has_css_module(page: &PageDom, url: &str) -> bool {
    page.css_module_sheets.borrow().contains_key(url)
}

/// Per-document WHATWG import-map state used to resolve declarative stylesheet specifiers.
#[derive(Default)]
pub(crate) struct ImportMapRules {
    imports: BTreeMap<String, String>,
    scopes: BTreeMap<String, BTreeMap<String, String>>,
}

impl ImportMapRules {
    /// Merges a parsed JSON `<script type="importmap">` resolved against `base` into the map.
    pub(crate) fn record(&mut self, source: &str, base: &str) {
        let Ok(serde_json::Value::Object(root)) = serde_json::from_str::<serde_json::Value>(source) else {
            return;
        };
        let Ok(base_url) = url::Url::parse(base) else { return };
        if let Some(serde_json::Value::Object(imports)) = root.get("imports") {
            record_specifier_map(&mut self.imports, imports, &base_url);
        }
        if let Some(serde_json::Value::Object(scopes)) = root.get("scopes") {
            for (scope_key, scope_val) in scopes {
                let Some(scope_obj) = scope_val.as_object() else { continue };
                let Ok(scope_url) = base_url.join(scope_key) else { continue };
                let entry = self.scopes.entry(scope_url.to_string()).or_default();
                record_specifier_map(entry, scope_obj, &base_url);
            }
        }
    }

    /// Resolves `specifier` relative to `base` using scopes (longest prefix first), top-level
    /// `imports`, and URL-like fallback per WHATWG HTML "resolve a module specifier".
    pub(crate) fn resolve(&self, specifier: &str, base: &str) -> Option<String> {
        let base_url = url::Url::parse(base).ok();
        let as_url = base_url.as_ref().and_then(|b| resolve_url_like_specifier(specifier, b));
        let normalized = as_url.as_deref().unwrap_or(specifier);

        let mut scope_keys: Vec<&String> = self.scopes.keys().collect();
        scope_keys.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| b.cmp(a)));
        for scope_prefix in scope_keys {
            if scope_prefix == base || (scope_prefix.ends_with('/') && base.starts_with(scope_prefix.as_str())) {
                if let Some(map) = self.scopes.get(scope_prefix.as_str()) {
                    if let Some(hit) = resolve_imports_match(normalized, as_url.as_deref(), map) {
                        return hit;
                    }
                }
            }
        }

        if let Some(hit) = resolve_imports_match(normalized, as_url.as_deref(), &self.imports) {
            return hit;
        }

        as_url
    }
}

fn normalize_specifier_key(spec: &str, base: &url::Url) -> String {
    resolve_url_like_specifier(spec, base).unwrap_or_else(|| spec.to_owned())
}

fn resolve_url_like_specifier(spec: &str, base: &url::Url) -> Option<String> {
    if spec.starts_with('/') || spec.starts_with("./") || spec.starts_with("../") {
        base.join(spec).ok().map(|u| u.to_string())
    } else if let Ok(u) = url::Url::parse(spec) {
        Some(u.to_string())
    } else {
        None
    }
}

fn record_specifier_map(
    target: &mut BTreeMap<String, String>,
    map: &serde_json::Map<String, serde_json::Value>,
    base_url: &url::Url,
) {
    for (k, v) in map {
        if k.is_empty() {
            continue;
        }
        let Some(addr) = v.as_str() else { continue };
        let norm_key = normalize_specifier_key(k, base_url);
        let Some(resolved_addr) = resolve_url_like_specifier(addr, base_url) else { continue };
        if norm_key.ends_with('/') && !resolved_addr.ends_with('/') {
            continue;
        }
        target.entry(norm_key).or_insert(resolved_addr);
    }
}

/// Returns `Some(Some(url))` if a rule matched, `Some(None)` if matched to null/blocked, `None`
/// if no import-map rule matched.
fn resolve_imports_match(
    normalized: &str,
    as_url: Option<&str>,
    map: &BTreeMap<String, String>,
) -> Option<Option<String>> {
    let mut keys: Vec<&String> = map.keys().collect();
    keys.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| b.cmp(a)));
    for key in keys {
        let addr = &map[key.as_str()];
        if key.as_str() == normalized {
            return Some(Some(addr.clone()));
        }
        if key.ends_with('/') && normalized.starts_with(key.as_str()) {
            // Backtracking check is not needed for path-normalized URLs unless `..` climbs above prefix.
            let suffix = &normalized[key.len()..];
            if let Some(_) = as_url {
                if !key.contains("://") && !key.starts_with("data:") {
                    continue;
                }
            }
            if let Ok(joined) = url::Url::parse(addr).and_then(|u| u.join(suffix)) {
                return Some(Some(joined.to_string()));
            }
        }
    }
    None
}

/// Records a successfully parsed `<script type="importmap">` on `page`.
pub fn record_import_map(page: &PageDom, source: &str, base: &str) {
    page.import_map_rules.borrow_mut().record(source, base);
}

/// Resolves a CSS module specifier for `page` against its document base URL and import maps.
pub(crate) fn resolve_specifier(page: &PageDom, specifier: &str, base: &str) -> Option<String> {
    page.import_map_rules.borrow().resolve(specifier, base)
}

fn decode_css_data_url(url: &str) -> Option<String> {
    let (mime, bytes) = pyro_net::data_url::parse_str(url)?;
    let essence = pyro_net::parse_content_type(&mime).0;
    if !essence.eq_ignore_ascii_case("text/css") {
        return None;
    }
    Some(crate::module_script::utf8_decode(&bytes))
}

/// Completes a CSS module for `url` on `page`, returning the canonical `Rc<Constructed>` sheet
/// and swapping out any declarative `shadowrootadoptedstylesheets` placeholders waiting on `url`.
pub fn complete_css_module(
    page: &Rc<PageDom>,
    url: &str,
    text: &str,
    base_url: Option<&str>,
) -> Rc<Constructed> {
    let sheet = {
        let mut sheets = page.css_module_sheets.borrow_mut();
        if let Some(existing) = sheets.get(url) {
            existing.clone()
        } else {
            let effective_base = base_url.or(Some(url)).map(str::to_owned);
            let s = Constructed::new_with_base(page, String::new(), false, effective_base);
            s.replace(text);
            sheets.insert(url.to_owned(), s.clone());
            s
        }
    };

    let waiters = page.pending_css_adopted.borrow_mut().remove(url).unwrap_or_default();
    if waiters.is_empty() {
        return sheet;
    }

    let realm_opt = page.main_world_realm();
    let scope_opt = realm_opt.as_ref().and_then(|r| r.scope().ok());
    for (sr, placeholder) in waiters {
        let mut updated = false;
        let next_sheets = {
            let mut adopted = page.adopted_sheets.borrow_mut();
            if let Some(list) = adopted.get_mut(&sr) {
                for slot in list.iter_mut() {
                    if Rc::ptr_eq(slot, &placeholder) {
                        *slot = sheet.clone();
                        updated = true;
                    }
                }
                updated.then(|| list.clone())
            } else {
                None
            }
        };
        if let Some(next_sheets) = next_sheets {
            let texts = next_sheets.iter().map(|c| (c.id, c.applied_text())).collect();
            page.set_adopted_sheets(sr, texts);
            if let Some(ref s) = scope_opt {
                sync_adopted_target(s, page, sr, &next_sheets);
            } else {
                let mut sync_q = page.pending_adopted_js_sync.borrow_mut();
                if !sync_q.contains(&sr) {
                    sync_q.push(sr);
                }
            }
        }
    }

    sheet
}

/// Clears any pending declarative placeholders waiting on `url` after its fetch failed (the
/// empty placeholder `CSSStyleSheet` instances remain in `adoptedStyleSheets`).
pub fn fail_css_module(page: &PageDom, url: &str) {
    page.pending_css_adopted.borrow_mut().remove(url);
}

/// Synchronizes a shadow root's existing JS `ADOPTED_TARGET` array (if already materialized) with
/// `sheets`.
pub(crate) fn sync_adopted_target(s: &Scope<'_>, page: &Rc<PageDom>, sr: NodeId, sheets: &[Rc<Constructed>]) {
    let Ok(holder) = crate::node::wrap_node(s, page, sr) else { return };
    let Ok(Some(target)) = s.get_hidden(holder, ADOPTED_TARGET) else { return };
    let Some(target) = target.as_object() else { return };
    let _ = target.set_atom("length", s.number(0.0));
    for (i, c) in sheets.iter().enumerate() {
        if let Ok(wrapper) = constructed_wrapper(s, c) {
            let _ = define_adopted_index(s, page, target, i as u32, wrapper.value());
        }
    }
}

/// Drains any pending declarative `shadowrootadoptedstylesheets` attachments queued on `page`'s DOM,
/// adopting resolved/data sheets synchronously and starting async module fetches for HTTP(S) URLs.
pub fn drain_shadow_adopted(page: &Rc<PageDom>) {
    if page.is_disposed() {
        return;
    }
    let pending = {
        let Ok(mut dom) = page.dom.try_borrow_mut() else { return };
        if !dom.has_pending_shadow_adopted() {
            return;
        }
        dom.take_pending_shadow_adopted(page.document())
    };
    if pending.is_empty() {
        return;
    }
    let base = page
        .dom
        .try_borrow()
        .ok()
        .and_then(|d| d.document_base_url(page.document()).ok().map(str::to_owned))
        .unwrap_or_default();

    let mut to_fetch: Vec<String> = Vec::new();
    for (sr, raw) in pending {
        let mut seen_tokens: Vec<&str> = Vec::new();
        let mut sheets: Vec<Rc<Constructed>> = Vec::new();
        for token in raw.split_ascii_whitespace() {
            if seen_tokens.contains(&token) {
                continue;
            }
            seen_tokens.push(token);
            let Some(url) = resolve_specifier(page, token, &base) else { continue };
            let cached = page.css_module_sheets.borrow().get(&url).cloned();
            if let Some(cached) = cached {
                sheets.push(cached);
            } else if url.starts_with("data:") {
                if let Some(css_text) = decode_css_data_url(&url) {
                    let sheet = complete_css_module(page, &url, &css_text, Some(&url));
                    sheets.push(sheet);
                }
            } else if url.starts_with("http:") || url.starts_with("https:") {
                let placeholder = Constructed::new(page, String::new(), false);
                sheets.push(placeholder.clone());
                let mut waiting = page.pending_css_adopted.borrow_mut();
                let list = waiting.entry(url.clone()).or_default();
                if list.is_empty() && !to_fetch.contains(&url) {
                    to_fetch.push(url);
                }
                list.push((sr, placeholder));
            }
        }
        if !sheets.is_empty() {
            adopt(page, sr, sheets);
        }
    }

    if !to_fetch.is_empty() {
        if let Some(hooks) = page.hooks() {
            for url in to_fetch {
                hooks.fetch_css_module(&url);
            }
        }
    }
}

/// Ensures any declarative placeholder swaps performed before a JS realm/scope was available are
/// reflected in `ADOPTED_TARGET`.
pub(crate) fn flush_adopted_js_sync(s: &Scope<'_>, page: &Rc<PageDom>) {
    let pending = std::mem::take(&mut *page.pending_adopted_js_sync.borrow_mut());
    for sr in pending {
        if let Some(sheets) = page.adopted_sheets.borrow().get(&sr).cloned() {
            sync_adopted_target(s, page, sr, &sheets);
        }
    }
}

/// Helper used by `PageDom` initialization cleanly without exposing internal map defaults.
pub(crate) fn new_import_map_rules() -> RefCell<ImportMapRules> {
    RefCell::new(ImportMapRules::default())
}
