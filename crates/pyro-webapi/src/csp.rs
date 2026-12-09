//! Content Security Policy enforcement for a page's (or a worker's) fetches: its CSP list as a
//! [`pyro_net::csp::PolicyList`], the pre-request checks of the fetch paths with their
//! violations reported, and `securitypolicyviolation`.
//!
//! The list of a document is what `pyro_dom::Dom::csp_policies` recorded for it (headers, then
//! `<meta>`); a worker's is what its own document there holds (its script's response headers,
//! or its owner's when the script was `data:` or `blob:`). `'self'` is the context's origin.
//!
//! A check gives back a [`RequestCsp`] for the request: the client runs the check again on each
//! redirect hop, and the initiator reports what those found once the request ended
//! ([`report_guard`]). Violations fire as `securitypolicyviolation`
//! (SecurityPolicyViolationEvent, the Trusted Types module's class) at the element that made the
//! request, else the document (a worker's global in a worker), each in a task of its own,
//! bubbling and composed. In the same task, after the event, a document's violation goes to
//! `crate::csp_report` for its `report-uri` / `report-to` reports ([`report_parts`]); a worker's
//! sends none yet.
//!
//! Provenance: a request carries a nonce only from its initiating element's own
//! \[\[CryptographicNonce\]\] slot ([`element_initiator`]), or, for a module import, from the
//! nonce its referring script's element passed down (the browser loader's module options,
//! keyed by the referring script the engine names); everything else is unattributed and
//! matches no nonce-source.
//!
//! WebAssembly compilation ([`wasm_allowed`]) is gated at the JS level (install.js
//! `wasmStreaming`, armed by [`sync_wasm_gate`] in realms whose policies need it).
//!
//! Not covered (explicitly): a local-scheme document
//! (`about:blank`, `about:srcdoc`, `blob:`, `data:`, a `javascript:` result) inherits its
//! policies ([`InheritedCsp`]) from its parent, else its popup's creator (a `javascript:` result
//! from the document it replaces), not from the document that started its navigation;
//! `frame-src` is checked against the parent's policies (a `javascript:` navigation against its
//! initiator's, [`NavigationInitiator`]); `Page.setBypassCSP` applies from
//! the next document committed; a blocked `sendBeacon` sends nothing and still returns true
//! (as Chrome). `setTimeout`/`setInterval` strings are checked when the timer is set
//! (`trusted_types::timer_handler_source`), as Chrome.
//!
//! Inline styles ([`resolve_inline_styles`]): an HTML `<style>` is checked (`style-src-elem`,
//! its nonce and text) at each update of its style block, a `style` attribute
//! (`style-src-attr`, its hashes with `'unsafe-hashes'`) at each write by the parser or a script
//! and when its element joins the document. pyro-dom records what waits; it is checked before
//! anything reads styles (layout, `el.style`, `document.styleSheets`, the `sheet`) and after each
//! task. A blocked `<style>` has no sheet and fires `error`; a blocked attribute declares
//! nothing. CSSOM writes (`el.style.x = …`), constructed sheets and `insertRule` are not checked
//! (as Chrome). Violations carry no source position.

use std::rc::Rc;
use std::sync::Arc;

use pyro_dom::NodeId;
use pyro_js::{JsError, JsResult, Scope, Value};
use pyro_net::csp::{CspRequest, Disposition, PolicyList, PolicySource, RequestCsp, RequestDest, Violation};

use crate::page::PageDom;

pub use pyro_net::csp::{InlineKind, ScriptInitiator, BLOCKED_BY_CSP};

/// An enforced policy blocked the request (its violations were reported).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Blocked;

/// The nonce CSP may match for `el`: its \[\[CryptographicNonce\]\] slot when `el` is nonceable
/// (CSP3 "is element nonceable": no attribute name or value holds `<script` or `<style`, nor
/// `<link` as in Chrome, the dangling-markup case), else empty.
pub fn element_nonce(page: &PageDom, el: NodeId) -> String {
    let nonce = page.cryptographic_nonce(el);
    // CSP3 §6.6.1.1: strip leading and trailing ASCII whitespace from the element's nonce.
    let trimmed = nonce.trim_matches(|c: char| matches!(c, '\t' | '\n' | '\x0C' | '\r' | ' '));
    if trimmed.is_empty() || !nonceable(page, el) {
        return String::new();
    }
    trimmed.to_owned()
}

fn nonceable(page: &PageDom, el: NodeId) -> bool {
    let dom = page.dom.borrow();
    let Ok(attrs) = dom.attributes(el) else { return false };
    // CSP3 "is element nonceable" step 2: the parser saw a duplicate attribute on its start tag.
    !dom.had_duplicate_attributes(el) && !attrs.iter().any(|a| holds_markup(&a.name.local) || holds_markup(&a.value))
}

/// Whether an attribute name or value holds the start of a `<script`, `<style` or (Chrome's
/// `ContentSecurityPolicy::IsNonceableElement` addition) `<link` tag, ASCII case-insensitively.
fn holds_markup(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("<script") || lower.contains("<style") || lower.contains("<link")
}

/// The initiator of a request `el` makes (`parser_inserted`: its parser metadata), with its
/// nonce read from the element itself ([`element_nonce`]): the only way a request carries a
/// nonce.
pub fn element_initiator(page: &PageDom, el: NodeId, parser_inserted: bool) -> ScriptInitiator {
    ScriptInitiator::Element { nonce: element_nonce(page, el), parser_inserted }
}

/// The serialized origin `'self'` means for `page` (`None`: opaque).
/// The origin CSP's `'self'` means in `page`: its document's, or for a sandboxed document,
/// whose own origin is opaque, the precursor origin it would have without the sandbox (as
/// Chrome; [`PageDom::set_csp_precursor_origin`]). `None`: no origin `'self'` matches.
pub fn self_origin(page: &PageDom) -> Option<String> {
    crate::storage::document_origin(page).or_else(|| page.csp_precursor_origin())
}

/// `page`'s CSP list (its document's), `None` when it has no policy.
pub fn policy_list(page: &PageDom) -> Option<Arc<PolicyList>> {
    // A document with a `Connection-Allowlist` has a list for it alone: every initiator that
    // checks CSP checks the allowlist too, and one without it pays for one empty-slot test.
    let allowlist = page.connection_allowlist();
    if page.dom.borrow().csp_policies(page.document()).is_empty() && allowlist.is_none() {
        return None;
    }
    let origin = self_origin(page);
    let mut list = PolicyList::for_origin(origin.as_deref());
    for policy in page.dom.borrow().csp_policies(page.document()) {
        let disposition = if policy.report_only { Disposition::Report } else { Disposition::Enforce };
        let source = if policy.meta { PolicySource::Meta } else { PolicySource::Header };
        list.add(&policy.text, source, disposition);
    }
    list.allowlist = allowlist;
    (!list.is_empty() || list.has_allowlist()).then(|| Arc::new(list))
}

/// Whether an enforced (not report-only) policy of `page`'s document has the
/// `upgrade-insecure-requests` directive (Upgrade Insecure Requests §3.1), by header, `<meta>` or inheritance.
pub(crate) fn upgrades_insecure_requests(page: &PageDom) -> bool {
    let dom = page.dom.borrow();
    dom.csp_policies(page.document()).iter().any(|policy| {
        !policy.report_only
            && policy.text.split([',', ';']).any(|d| {
                d.trim_matches(|c: char| c.is_ascii_whitespace())
                    .split(|c: char| c.is_ascii_whitespace())
                    .next()
                    .is_some_and(|name| name.eq_ignore_ascii_case("upgrade-insecure-requests"))
            })
    })
}

/// Whether an enforced policy of `page`'s document rewrites or blocks requests by scheme
/// (`upgrade-insecure-requests`, `block-all-mixed-content`): a response fetched before such a
/// policy arrived (a later `<meta>`) must not stand in for a request it would change.
pub fn rewrites_requests(page: &PageDom) -> bool {
    let dom = page.dom.borrow();
    dom.csp_policies(page.document()).iter().any(|policy| {
        !policy.report_only
            && policy.text.split([',', ';']).any(|d| {
                d.trim_matches(|c: char| c.is_ascii_whitespace())
                    .split(|c: char| c.is_ascii_whitespace())
                    .next()
                    .is_some_and(|name| {
                        name.eq_ignore_ascii_case("upgrade-insecure-requests")
                            || name.eq_ignore_ascii_case("block-all-mixed-content")
                    })
            })
    })
}

/// The policies of `page`'s document as delivered (each with its delivery, header or `<meta>`,
/// and disposition), for a worker that inherits them (a `data:` or `blob:` script).
pub fn inherited_policies(page: &PageDom) -> Vec<pyro_dom::CspPolicy> {
    page.dom.borrow().csp_policies(page.document()).to_vec()
}

/// What a local-scheme document (`about:blank`, `about:srcdoc`, `blob:`, `data:`, a
/// `javascript:` result) takes from the document it inherits from (CSP3 § 4.2.1, HTML policy
/// containers): a copy of its policies, so a `<meta>` of its own adds to its list only, and the
/// origin its `'self'` means.
#[derive(Clone, Debug, Default)]
pub struct InheritedCsp {
    pub policies: Vec<pyro_dom::CspPolicy>,
    pub self_origin: Option<String>,
    /// The cross-origin embedder policy of the same policy container (HTML § 7.1.4 "embedder policy"
    /// is inherited with the CSP list by local-scheme documents).
    pub embedder_policy: pyro_net::EmbedderPolicy,
    /// Its reporting parts (`report-to`, the report-only policy), inherited the same way.
    pub embedder_reporting: pyro_net::EmbedderReporting,
    /// The creator's `Connection-Allowlist` (its policy container's, so an `about:blank`, `srcdoc`
    /// or `blob:` document, or a popup's first document, cannot connect where its creator
    /// could not).
    pub connection_allowlist: Option<Arc<pyro_net::connection_allowlist::ConnectionPolicy>>,
    /// The creator's Integrity Policy (also part of its policy container).
    pub integrity_policy: Option<Arc<crate::integrity_policy::IntegrityPolicy>>,
}

impl InheritedCsp {
    /// `page`'s, now.
    pub fn of(page: &PageDom) -> InheritedCsp {
        InheritedCsp {
            policies: inherited_policies(page),
            self_origin: self_origin(page),
            embedder_policy: page.embedder_policy(),
            embedder_reporting: page.embedder_reporting(),
            connection_allowlist: page.connection_allowlist(),
            integrity_policy: page.integrity_policy(),
        }
    }

    /// Gives `page`'s document, new and its parser not started, these policies. When its own
    /// origin is opaque (`data:`, a sandboxed frame) and nothing set its precursor origin yet,
    /// `'self'` keeps meaning the creator's origin (as Chrome).
    pub fn apply(&self, page: &PageDom) {
        page.set_embedder_policy(self.embedder_policy);
        page.set_embedder_reporting(self.embedder_reporting.clone());
        if self.connection_allowlist.is_some() {
            page.set_connection_allowlist(self.connection_allowlist.clone());
        }
        if self.integrity_policy.is_some() {
            page.set_integrity_policy(self.integrity_policy.clone());
        }
        if !self.policies.is_empty() {
            let _ = page.dom.borrow_mut().inherit_csp_policies(page.document(), &self.policies);
        }
        if self.self_origin.is_some() && self_origin(page).is_none() {
            page.set_csp_precursor_origin(self.self_origin.clone());
        }
    }
}

/// Whether `page`'s document has a CSP policy (a cheap test before capturing a source location).
pub(crate) fn has_policies(page: &PageDom) -> bool {
    !page.dom.borrow().csp_policies(page.document()).is_empty()
}

/// The `Content-Security-Policy` and `-Report-Only` values of a worker script's response, each
/// header's values joined with `,` (CSP3 §4.2.2: they are the worker global's own list). A value
/// is read as Latin-1 bytes like any header value: one with a non-ASCII byte must still apply
/// (dropping it would leave the worker with no policy at all).
pub(crate) fn response_policies(headers: &pyro_net::http::HeaderMap) -> (String, String) {
    let joined = |name: &str| {
        headers
            .get_all(name)
            .iter()
            .map(|v| v.as_bytes().iter().map(|&b| char::from(b)).collect::<String>())
            .collect::<Vec<_>>()
            .join(",")
    };
    (joined("content-security-policy"), joined("content-security-policy-report-only"))
}

/// The pre-request check of `request` against `page`'s CSP list (CSP3 "Should request be
/// blocked by Content Security Policy?"). Its violations are reported at `target` (an element of
/// the document), else the document. `Ok` carries the guard the request should carry for its
/// redirects (`None`: the page has no policy).
pub fn check_request(page: &Rc<PageDom>, request: CspRequest, target: Option<NodeId>) -> Result<Option<Arc<RequestCsp>>, Blocked> {
    check_request_located(page, request, target, None)
}

/// [`check_request`] with an explicit script [`SourceLocation`] for violations.
pub fn check_request_located(
    page: &Rc<PageDom>,
    request: CspRequest,
    target: Option<NodeId>,
    location: Option<&SourceLocation>,
) -> Result<Option<Arc<RequestCsp>>, Blocked> {
    match policy_list(page) {
        Some(list) => check_request_with_located(page, list, request, target, location),
        None => Ok(None),
    }
}

/// [`check_request_located`] using a pre-captured CSP `PolicyList` snapshot when available
/// (`Some(None)` means the document had no policies at request initiation time).
pub fn check_image_request_located(
    page: &Rc<PageDom>,
    request: CspRequest,
    target: Option<NodeId>,
    location: Option<&SourceLocation>,
    snapshot: Option<Option<Arc<PolicyList>>>,
) -> Result<Option<Arc<RequestCsp>>, Blocked> {
    match snapshot {
        Some(Some(list)) => check_request_with_located(page, list, request, target, location),
        Some(None) => Ok(None),
        None => check_request_located(page, request, target, location),
    }
}

/// [`check_request`] against `list` (another context's, as a worker's owner's).
pub fn check_request_with(
    page: &Rc<PageDom>,
    list: Arc<PolicyList>,
    request: CspRequest,
    target: Option<NodeId>,
) -> Result<Option<Arc<RequestCsp>>, Blocked> {
    check_request_with_located(page, list, request, target, None)
}

fn check_request_with_located(
    page: &Rc<PageDom>,
    list: Arc<PolicyList>,
    request: CspRequest,
    target: Option<NodeId>,
    location: Option<&SourceLocation>,
) -> Result<Option<Arc<RequestCsp>>, Blocked> {
    let mut outcome = list.pre_request(&request);
    locate(&mut outcome.violations, location);
    report(page, outcome.violations, target);
    if outcome.blocked {
        return Err(Blocked);
    }
    Ok(Some(RequestCsp::new(list, request)))
}

/// [`check_request`] for an initiator that hands a blocked request to the client anyway, to
/// fail through its own network-error path: the guard to set as `Request::csp` (one that blocks
/// the request when an enforced policy did), `None` without a policy.
pub fn guard_request(page: &Rc<PageDom>, request: CspRequest, target: Option<NodeId>) -> Option<Arc<RequestCsp>> {
    let list = policy_list(page)?;
    let outcome = list.pre_request(&request);
    report(page, outcome.violations, target);
    Some(if outcome.blocked { RequestCsp::blocked(list, request) } else { RequestCsp::new(list, request) })
}

/// The guard of a connection to `url` that `page`'s document makes and no CSP directive governs (a
/// navigation a script, a link or a form started, a service worker's script), when the document has a
/// `Connection-Allowlist`; `None` without one, so any other document's is not looked at. The pre-request check ran
/// (violations reported); a guard that blocks the request when the allowlist refused it, which
/// the client then fails unsent and which checks each redirect hop.
pub fn allowlist_guard(page: &Rc<PageDom>, url: &url::Url) -> Option<Arc<RequestCsp>> {
    let list = policy_list(page).filter(|list| list.has_allowlist())?;
    let request = CspRequest::new(url.clone(), RequestDest::Other);
    let outcome = list.pre_request(&request);
    report(page, outcome.violations, None);
    Some(if outcome.blocked { RequestCsp::blocked(list, request) } else { RequestCsp::new(list, request) })
}

/// Whether the Connection-Allowlist of document `page` refuses a navigation of ANOTHER browsing
/// context it asks for (`window.open`, a link or form with a target): that is a connection of
/// `page`, though the window it opens, or reuses by name, has no allowlist of its own to check
/// the load against. The violation is reported to `page`. False without an allowlist, or for a URL
/// that does not parse (the navigation fails on its own).
pub fn allowlist_refuses_navigation(page: &Rc<PageDom>, url: &str) -> bool {
    allowlist_navigation_guard(page, url).is_some_and(|guard| guard.blocks_request())
}

/// [`allowlist_guard`] for a navigation of another browsing context `page` asks for at `url`
/// (see [`allowlist_refuses_navigation`]): when it does not block, the guard checks each redirect
/// hop of the navigation. `None` without an allowlist or for a URL that does not parse.
pub fn allowlist_navigation_guard(page: &Rc<PageDom>, url: &str) -> Option<Arc<RequestCsp>> {
    let url = url::Url::parse(url).ok()?;
    allowlist_guard(page, &url)
}

/// CSP3 "Should element's inline type behavior be blocked?" for `page`: an inline `<script>`
/// (its `nonce`), an event handler attribute, a `javascript:` URL (`source`: the text whose
/// hash may be listed). Violations at `target`, else the document. Whether it may run.
pub fn inline_allowed(page: &Rc<PageDom>, kind: InlineKind, nonce: &str, source: &str, target: Option<NodeId>) -> bool {
    inline_allowed_in(page, policy_list(page).as_deref(), kind, nonce, source, target)
}

/// [`inline_allowed`] against `list`: another context's policies, as a navigation's initiator's
/// snapshotted when the navigation started (a `javascript:` URL is checked against the
/// document that navigated, not the one it runs in). Violations are reported at `page` (that
/// initiator). `None`: no policy, allowed.
pub fn inline_allowed_in(
    page: &Rc<PageDom>,
    list: Option<&PolicyList>,
    kind: InlineKind,
    nonce: &str,
    source: &str,
    target: Option<NodeId>,
) -> bool {
    inline_allowed_in_at(page, list, kind, nonce, source, target, None)
}

/// [`inline_allowed_in`] with the violations located at `location` (the script that navigated
/// to the `javascript:` URL, captured when it did).
pub fn inline_allowed_in_at(
    page: &Rc<PageDom>,
    list: Option<&PolicyList>,
    kind: InlineKind,
    nonce: &str,
    source: &str,
    target: Option<NodeId>,
    location: Option<&SourceLocation>,
) -> bool {
    let Some(list) = list else { return true };
    let mut outcome = list.inline_check(kind, nonce, source);
    locate(&mut outcome.violations, location);
    report(page, outcome.violations, target);
    !outcome.blocked
}

/// [`inline_allowed`] for an inline `<script>` a script inserted ([`PolicyList::inserted_script_inline_check`]:
/// `'strict-dynamic'` trusts it).
pub fn inserted_script_allowed(page: &Rc<PageDom>, nonce: &str, source: &str, target: NodeId) -> bool {
    let Some(list) = policy_list(page) else { return true };
    let outcome = list.inserted_script_inline_check(nonce, source);
    report(page, outcome.violations, Some(target));
    !outcome.blocked
}

/// [`inline_allowed`] for an inline `<script type="speculationrules">` element (`script_inserted`
/// true when added by script rather than the HTML parser, so `'strict-dynamic'` trusts it).
pub fn speculation_rules_allowed(page: &Rc<PageDom>, nonce: &str, source: &str, target: NodeId, script_inserted: bool) -> bool {
    let Some(list) = policy_list(page) else { return true };
    let outcome = list.speculation_rules_inline_check(nonce, source, script_inserted);
    report(page, outcome.violations, Some(target));
    !outcome.blocked
}

/// Runs the inline style checks waiting in `page`'s document (pyro-dom records them: a `style`
/// attribute set, a `<style>` updated, in a document with policies), each reporting its
/// violations at its element. Nothing to do (one `RefCell` check) without them; nothing either
/// while the DOM is borrowed (the next read or task runs them).
pub fn resolve_inline_styles(page: &Rc<PageDom>) {
    resolve_base_uri(page);
    let pending = {
        let Ok(mut dom) = page.dom.try_borrow_mut() else { return };
        if !dom.has_pending_style_checks() {
            return;
        }
        dom.take_pending_style_checks(page.document())
    };
    for el in pending.elements {
        style_element_allowed(page, el);
    }
    if pending.attributes.is_empty() {
        return;
    }
    let list = policy_list(page);
    for el in pending.attributes {
        let text = page.dom.borrow().get_attribute(el, "style").ok().flatten().map(str::to_owned);
        let Some(text) = text else {
            page.dom.borrow_mut().set_style_attribute_blocked(el, None);
            continue;
        };
        let allowed = inline_allowed_in(page, list.as_deref(), InlineKind::StyleAttribute, "", &text, Some(el));
        page.dom.borrow_mut().set_style_attribute_blocked(el, (!allowed).then_some(text.as_str()));
    }
}

/// Enforces the calling document's `style-src-attr` and `style-src-elem` CSP silently on inline
/// styles parsed into a `DOMParser` document `doc` (no violation events or console warnings are emitted).
pub fn enforce_domparser_inline_styles(page: &Rc<PageDom>, doc: NodeId) {
    let Some(list) = policy_list(page) else { return };
    let mut styled_attrs = Vec::new();
    let mut style_elems = Vec::new();
    {
        let dom = page.dom.borrow();
        let mut stack = vec![doc];
        while let Some(node) = stack.pop() {
            if let Ok(Some(text)) = dom.get_attribute(node, "style") {
                styled_attrs.push((node, text.to_owned()));
            }
            if let Ok(e) = dom.element(node) {
                if e.is_html() && &*e.name.local == "style" && pyro_dom::Dom::style_type_is_css(e.attr("type")) {
                    let nonce = e.attr("nonce").unwrap_or("").to_owned();
                    let text = dom.child_text_content(node).into_owned();
                    style_elems.push((node, nonce, text));
                }
            }
            if let Ok(children) = dom.children(node) {
                for child in children {
                    stack.push(child);
                }
            }
        }
    }
    if styled_attrs.is_empty() && style_elems.is_empty() {
        return;
    }
    let mut dom = page.dom.borrow_mut();
    for (el, text) in styled_attrs {
        let outcome = list.inline_check(InlineKind::StyleAttribute, "", &text);
        if outcome.blocked {
            dom.set_style_attribute_blocked(el, Some(text.as_str()));
        }
    }
    for (el, nonce, text) in style_elems {
        let outcome = list.inline_check(InlineKind::Style, &nonce, &text);
        if outcome.blocked {
            dom.set_style_element_blocked(el, true);
        }
    }
}

/// CSP3 §6.3.2 "Does a base-uri check pass": the first `<base href>` of `page`'s document, once per
/// element and URL it resolves to. A violation is reported at the document (Chrome's
/// `AllowBaseURI` names no element); a `<base>` the policies refuse is ignored (the document
/// base URL stays the fallback: [`pyro_dom::Dom::document_base_url`] reads the verdict, and
/// ignores one that is not in yet). Nothing to do (one `RefCell` check) without a pending check.
pub fn resolve_base_uri(page: &Rc<PageDom>) {
    let (el, url) = {
        let Ok(mut dom) = page.dom.try_borrow_mut() else { return };
        if !dom.has_pending_base_checks() {
            return;
        }
        match dom.take_pending_base_checks(page.document()) {
            Some(pending) => pending,
            None => return,
        }
    };
    let allowed = match policy_list(page) {
        Some(list) => {
            let outcome = list.base_uri_check(&url);
            report(page, outcome.violations, None);
            !outcome.blocked
        }
        None => true,
    };
    page.dom.borrow_mut().set_base_verdict(page.document(), el, url.as_str(), allowed);
}

/// CSP `form-action` check for a form-submission speculation rule (no element).
/// Returns `true` if allowed, `false` if blocked (reporting violations on `page`).
pub fn check_form_action(page: &Rc<PageDom>, url: &url::Url) -> bool {
    if let Some(list) = policy_list(page) {
        let outcome = list.form_action_check(url, false);
        report(page, outcome.violations, None);
        if outcome.blocked {
            return false;
        }
    }
    true
}

/// CSP3 "Should element's inline type behavior be blocked?" for the HTML `<style>` `el` of
/// `page`'s document (`style-src-elem`: its nonce, its text), once per update of its style block
/// (its style sheet generation): another update checks, and reports, again. Whether its sheet
/// applies. Without a policy, true at once.
pub fn style_element_allowed(page: &Rc<PageDom>, el: NodeId) -> bool {
    let text = {
        let dom = page.dom.borrow();
        if dom.node_document(el).ok() != Some(page.document()) {
            return !dom.style_element_blocked(el);
        }
        if dom.csp_policies(page.document()).is_empty() {
            return true;
        }
        let Ok(e) = dom.element(el) else { return true };
        // A `<style>` whose type is not CSS (`text/plain`, `module`) has no sheet: never checked
        // (Chrome reads the type first).
        if !pyro_dom::Dom::style_type_is_css(e.attr("type")) {
            return true;
        }
        let parsing = e.flags & pyro_dom::node::element_flags::STYLE_PARSING != 0;
        if !e.is_html() || &*e.name.local != "style" || parsing {
            return !dom.style_element_blocked(el);
        }
        let generation = dom.style_sheet_generation(el);
        if let Some((checked, blocked)) = dom.style_element_check(el) {
            if checked == generation {
                return !blocked;
            }
        }
        // A disconnected one has no sheet: checked when it is connected (a new update).
        if !dom.is_connected(el).unwrap_or(false) {
            return true;
        }
        let text = dom.child_text_content(el).into_owned();
        text
    };
    let nonce = element_nonce(page, el);
    let location = parser_location(page, el).or_else(|| {
        page.main_world_realm()
            .and_then(|realm| realm.scope().ok().and_then(|s| SourceLocation::running(&s)))
    });
    let allowed = inline_allowed_in_at(page, policy_list(page).as_deref(), InlineKind::Style, &nonce, &text, Some(el), location.as_ref());
    page.dom.borrow_mut().set_style_element_blocked(el, !allowed);
    allowed
}

/// A navigation initiator's CSP, snapshotted when it starts a navigation: its document (where
/// violations go) and its policy list (`None`: no policy).
#[derive(Clone)]
pub struct NavigationInitiator {
    pub page: Rc<PageDom>,
    pub list: Option<Arc<PolicyList>>,
    /// Where the script that navigated was when it did ([`NavigationInitiator::at`]); `None`
    /// without one: a blocked URL's violation is then unlocated.
    pub location: Option<SourceLocation>,
    /// The element a violation is reported at (an `<iframe>` navigating to its own `src`:
    /// Chrome fires `securitypolicyviolation` at the container); `None`: the document.
    pub target: Option<NodeId>,
}

impl NavigationInitiator {
    /// `page`'s policies, now.
    pub fn of(page: &Rc<PageDom>) -> NavigationInitiator {
        NavigationInitiator { page: page.clone(), list: policy_list(page), location: None, target: None }
    }

    /// This initiator, its violations located at the page script running in `s` now (read only
    /// when it has a policy).
    pub fn at(mut self, s: &Scope<'_>) -> NavigationInitiator {
        if self.list.is_some() {
            self.location = SourceLocation::running(s);
        }
        self
    }

    /// This initiator, its violations reported at the element `target`.
    pub fn on(mut self, target: NodeId) -> NavigationInitiator {
        self.target = Some(target);
        self
    }

    /// CSP3 for a `javascript:` navigation (`url`, the whole URL, is what a hash-source with
    /// 'unsafe-hashes' matches): `script-src-elem` of the initiator's policies. Whether its
    /// script may run.
    pub fn allows_javascript_url(&self, url: &str) -> bool {
        let (list, location) = (self.list.as_deref(), self.location.as_ref());
        inline_allowed_in_at(&self.page, list, InlineKind::Navigation, "", url, self.target, location)
    }
}

/// CSP3 "EnsureCSPDoesNotBlockStringCompilation" for `page`: `eval`, `Function` (`source`: the
/// compiled string). Violations at the document. Whether it may compile.
pub fn eval_allowed(page: &Rc<PageDom>, source: &str) -> bool {
    eval_allowed_at(page, source, None)
}

/// [`eval_allowed`] with the violations located at `location` (the script that called `eval`
/// or `Function`).
pub fn eval_allowed_at(page: &Rc<PageDom>, source: &str, location: Option<&SourceLocation>) -> bool {
    eval_allowed_at_tt(page, source, location, false)
}

/// [`eval_allowed_at`] with per-policy `'trusted-types-eval'` support when `trusted_types_enforced` is true.
pub fn eval_allowed_at_tt(
    page: &Rc<PageDom>,
    source: &str,
    location: Option<&SourceLocation>,
    trusted_types_enforced: bool,
) -> bool {
    let Some(list) = policy_list(page) else { return true };
    let mut outcome = list.eval_check_with_trusted_types(source, trusted_types_enforced);
    locate(&mut outcome.violations, location);
    report(page, outcome.violations, None);
    !outcome.blocked
}

/// CSP3 "EnsureCSPDoesNotBlockWasmByteCompilation" for `page` (a window's document or a worker's):
/// `script-src` (or `default-src`) without `'wasm-unsafe-eval'` or `'unsafe-eval'` blocks
/// WebAssembly compilation, reported with blockedURI `wasm-eval` at the document (a worker's
/// global). Whether it may compile.
pub fn wasm_allowed(page: &Rc<PageDom>) -> bool {
    let Some(list) = policy_list(page) else { return true };
    let outcome = list.wasm_eval_check();
    report(page, outcome.violations, None);
    !outcome.blocked
}

/// The hidden slot on a realm's module holder (its navigator) holding install.js `wasmStreaming`'s `arm` until it ran.
pub(crate) const WASM_GATE: &str = "lpWasmGateArm";

/// Before `page`'s scripts run in its realm `s` (a window's classic scripts, a worker's main
/// script): once a policy would check WebAssembly compilation (any `script-src` without
/// `'wasm-unsafe-eval'` or `'unsafe-eval'`, enforced or report-only), WebAssembly.compile,
/// instantiate and the Module constructor are replaced with ones that ask
/// [`wasm_allowed`] (install.js `wasmStreaming`; the streaming ones ask already). A realm
/// without such a policy keeps the natives untouched. Once armed it stays so (policies only
/// accumulate).
pub fn sync_wasm_gate(s: &Scope<'_>, page: &PageDom) {
    if page.dom.borrow().csp_policies(page.document()).is_empty() {
        return;
    }
    let Ok(holder) = crate::target::page_of(s).and_then(|page| crate::worker_scope::module_holder(s, &page)) else {
        return;
    };
    let Ok(Some(arm)) = s.get_hidden(holder, WASM_GATE) else { return };
    let Some(arm) = arm.as_object() else { return };
    let checked = policy_list(page).is_some_and(|list| !list.wasm_eval_check().violations.is_empty());
    if !checked {
        return;
    }
    let _ = s.set_hidden(holder, WASM_GATE, s.undefined());
    if let Err(e) = arm.call(None, &[]) {
        s.report_exception(&e);
    }
}

/// Where a violation happened (CSP3 violation's source file, line number and column number):
/// the innermost frame of page script on the stack when the violating operation ran. The URL is
/// already stripped for reports ([`strip_source_file`]). Only ever read off a real stack: a
/// violation with no script on the stack (a parser-inserted handler or script) has none, and
/// reports an empty `sourceFile` with line and column 0.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceLocation {
    pub source_file: String,
    /// 1-based, as the engine's stack reports them.
    pub line: u32,
    pub column: u32,
}

impl SourceLocation {
    /// The location of the page script running in `s`, `None` when none is on the stack (only
    /// engine-internal frames, or a stack the engine could not give).
    pub fn running(s: &Scope<'_>) -> Option<SourceLocation> {
        let (mut url, line, column) = running_script_location(s)?;
        if url.starts_with("https://opaque.invalid/pyro-sanitized/") {
            if let Ok(page) = crate::target::page_of(s) {
                if let Some(real) = page.resolve_sanitized_script_url(&url) {
                    url = real;
                }
            }
        }
        Some(SourceLocation { source_file: strip_source_file(&url), line, column })
    }

    /// Fills `violation`'s source file, line and column.
    pub fn apply(&self, violation: &mut Violation) {
        violation.source_file = self.source_file.clone();
        violation.line = self.line;
        violation.column = self.column;
    }
}

/// Where the inline text of the parser-created `<script>` or `<style>` `node` of `page`'s document
/// is: where its start tag ends (Chrome locates an inline violation there). `None` for an element
/// no parser made (its violation is located by the script that made it, when one runs).
pub fn parser_location(page: &Rc<PageDom>, node: NodeId) -> Option<SourceLocation> {
    let (line, column) = page.dom.borrow().parser_start_position(node)?;
    Some(SourceLocation { source_file: strip_source_file(&page.document_url()), line, column })
}

/// Sets the location of each of `violations` (fresh from a check, without one).
pub(crate) fn locate(violations: &mut [Violation], location: Option<&SourceLocation>) {
    let Some(location) = location else { return };
    for violation in violations {
        location.apply(violation);
    }
}

/// URL prefixes of the engine's own scripts in a stack trace (pyro-webapi's modules and
/// pyro-js's helpers): never a violation's location.
const INTERNAL_URLS: [&str; 2] = ["pyro://", "lightpanda://"];

/// `(url, line, column)` of the innermost frame of page script on the stack of `s`, as the
/// engine reports it (unstripped).
pub fn running_script_location(s: &Scope<'_>) -> Option<(String, u32, u32)> {
    let stack = s.current_stack().ok()?;
    let mut offset = 0usize;
    for raw_line in stack.split_inclusive('\n') {
        offset += raw_line.len();
        let line = raw_line.trim_end_matches(['\r', '\n']);
        if line == "eval code@" || line.starts_with("eval code@:") || line == "anonymous@" || line.starts_with("anonymous@:") {
            let tail = caller_tail_after_natives(stack.get(offset..).unwrap_or(""));
            if let Some(url) = EVAL_SOURCE_URLS.with(|m| m.borrow().get(tail).cloned()) {
                return Some((url, 0, 0));
            }
        }
        if let Some(found) = parse_stack_frame(line) {
            return Some(found);
        }
    }
    None
}

std::thread_local! {
    static EVAL_SOURCE_URLS: std::cell::RefCell<std::collections::HashMap<String, String>> = Default::default();
}

/// Records any `//# sourceURL=` directive of string-compiled code (`eval`, `Function`) keyed by its
/// caller stack tail, or clears a prior entry at that tail when none is present.
pub(crate) fn note_eval_source_url(s: &Scope<'_>, code: &str) {
    let Ok(stack) = s.current_stack() else { return };
    let tail = caller_tail_after_natives(&stack);
    let url = parse_source_url(code);
    EVAL_SOURCE_URLS.with(|m| {
        let mut map = m.borrow_mut();
        match url {
            Some(u) => {
                if map.len() >= 256 && !map.contains_key(tail) {
                    map.clear();
                }
                map.insert(tail.to_owned(), u);
            }
            None => {
                map.remove(tail);
            }
        }
    });
}

fn caller_tail_after_natives(stack: &str) -> &str {
    let mut offset = 0usize;
    for raw_line in stack.split_inclusive('\n') {
        let line = raw_line.trim_end_matches(['\r', '\n']);
        let loc = line.split_once('@').map_or(line, |(_, l)| l);
        if loc == "[native code]" || INTERNAL_URLS.iter().any(|p| loc.starts_with(p)) {
            offset += raw_line.len();
            continue;
        }
        break;
    }
    stack.get(offset..).unwrap_or("")
}

fn parse_source_url(code: &str) -> Option<String> {
    for line in code.lines().rev() {
        let trimmed = line.trim_matches(|c: char| matches!(c, ' ' | '\t' | '\r'));
        let Some(rest) = trimmed.strip_prefix("//#").or_else(|| trimmed.strip_prefix("//@")) else {
            continue;
        };
        if !rest.starts_with([' ', '\t']) {
            continue;
        }
        let rest = rest.trim_start_matches([' ', '\t']);
        if let Some(val) = rest.strip_prefix("sourceURL=") {
            let url = val.split(|c: char| c.is_ascii_whitespace()).next().unwrap_or("");
            if !url.is_empty() {
                return Some(url.to_owned());
            }
        }
    }
    None
}

/// One JavaScriptCore stack line, `function@url:line:column` or `url:line:column`: its page
/// script location. `None` for native frames (`[native code]`), frames without a URL and the
/// engine's own scripts.
fn parse_stack_frame(frame: &str) -> Option<(String, u32, u32)> {
    let location = frame.split_once('@').map_or(frame, |(_, location)| location);
    let (rest, column) = location.rsplit_once(':')?;
    let (url, line) = rest.rsplit_once(':')?;
    if url.is_empty() || INTERNAL_URLS.iter().any(|prefix| url.starts_with(prefix)) {
        return None;
    }
    Some((url.to_owned(), line.parse().ok()?, column.parse().ok()?))
}

/// A violation's source file as `SecurityPolicyViolationEvent.sourceFile` shows it, as Chrome
/// does (WPT securitypolicyviolation/source-file.html): an http(s), ws(s) or ftp URL without
/// its fragment, query, username and password; any other URL is only its scheme (`data`,
/// `blob`, `file`, `about`, `javascript`, a custom one); a string that is not a URL (a relative
/// `sourceURL`) is empty.
pub fn strip_source_file(value: &str) -> String {
    let Ok(mut url) = url::Url::parse(value) else { return String::new() };
    if !matches!(url.scheme(), "http" | "https" | "ws" | "wss" | "ftp") {
        return url.scheme().to_owned();
    }
    url.set_fragment(None);
    url.set_query(None);
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.into()
}

thread_local! {
    /// The location event handler content attributes compiled now are set at, while
    /// [`with_handler_location`] runs (`Some(None)`: no script set them, the parser did).
    static HANDLER_LOCATION: std::cell::RefCell<Option<Option<SourceLocation>>> = const { std::cell::RefCell::new(None) };
}

/// Runs `f` with handler attributes compiled in it located at `location` instead of the script
/// on the stack: `drain_inline` compiles attributes the parser or a fragment parse made, whose
/// location is not that of whatever script triggered the drain.
pub(crate) fn with_handler_location<R>(location: Option<SourceLocation>, f: impl FnOnce() -> R) -> R {
    let previous = HANDLER_LOCATION.with(|l| l.borrow_mut().replace(location));
    let result = f();
    HANDLER_LOCATION.with(|l| *l.borrow_mut() = previous);
    result
}

/// The location of an event handler content attribute set now in `s`: the one
/// [`with_handler_location`] gives, else the running script's (`setAttribute`).
pub(crate) fn handler_location(s: &Scope<'_>) -> Option<SourceLocation> {
    match HANDLER_LOCATION.with(|l| l.borrow().clone()) {
        Some(location) => location,
        None => SourceLocation::running(s),
    }
}

/// Whether `page`'s policies make string compilation need a check: 2 when an enforced policy
/// lacks `'unsafe-eval'` for `script-src` (or `default-src`), 1 when only report-only ones do,
/// else 0 (the Trusted Types compile hooks' levels).
pub(crate) fn eval_level(page: &PageDom) -> u8 {
    let Some(list) = policy_list(page) else { return 0 };
    let mut level = 0;
    for policy in &list.policies {
        let Some(directive) = policy.directive_for("script-src") else { continue };
        if !pyro_net::csp::has_eval_hash(&directive.value)
            && directive.value.iter().any(|v| v.eq_ignore_ascii_case("'unsafe-eval'"))
        {
            continue;
        }
        level = level.max(if policy.disposition == Disposition::Report { 1 } else { 2 });
    }
    level
}

/// After a request that carried `guard` ended (or failed): reports the violations its redirect
/// checks found.
pub fn report_guard(page: &Rc<PageDom>, guard: Option<&Arc<RequestCsp>>, target: Option<NodeId>) {
    if let Some(guard) = guard {
        let violations = guard.take_violations();
        if !violations.is_empty() {
            report(page, violations, target);
        }
    }
}

/// Fires `securitypolicyviolation` for each of `violations` at `target` (while it is connected),
/// else at the document (a worker's global in a worker), each in a task of its own (CSP3
/// "report a violation" queues a task).
pub fn report(page: &Rc<PageDom>, violations: Vec<Violation>, target: Option<NodeId>) {
    for violation in violations {
        let weak = Rc::downgrade(page);
        page.post_task(Box::new(move || {
            let Some(page) = weak.upgrade().filter(|p| !p.is_disposed()) else { return };
            // A `Connection-Allowlist` violation fires no event: it is a Reporting API report only.
            if violation.effective_directive == pyro_net::connection_allowlist::DIRECTIVE {
                report_connection_allowlist(&page, &violation);
                return;
            }
            // CSP3 "strip URL for use in reports": the event and the reports name the blocked URL
            // without credentials or fragment, a non-HTTP(S) one by its scheme, and (Chrome) a
            // cross-origin frame or object by its origin alone.
            let mut violation = violation;
            violation.blocked_url = blocked_uri_for_report(&page, &violation);
            if violation.status_code == 0 {
                let url = page.document_url();
                if url.starts_with("http://") || url.starts_with("https://") {
                    violation.status_code = page.document_status();
                }
            }
            let Some(realm) = page.main_world_realm() else { return };
            let Ok(s) = realm.scope() else { return };
            if let Err(e) = dispatch(&s, &page, &violation, target) {
                s.report_exception(&e);
            }
            // CSP3 "report a violation": the reports follow the event in the same task, from a
            // worker global as from a document (the global's own network and policies; WPT
            // inside-worker/*-script-src check the `report-uri` reports of workers).
            let (report, targets) = report_parts(&violation);
            crate::csp_report::report_violation(&page, &report, &targets);
            crate::reporting::queue_csp_violation(&s, &page, &report);
        }));
    }
}

/// What the `securitypolicyviolation` event's `blockedURI` and the report bodies hold for `violation` in
/// `page`: CSP3 "strip URL for use in reports" ([`crate::csp_report::strip_url_for_report`]), and for
/// a `frame-src` or `object-src` violation of a URL of another origin than the document's the
/// origin alone (headless Chrome 2026-11: `frame-src` and `object-src` give `http://other:port`,
/// where `img-src`, `script-src`, `connect-src` keep the path and query). The document's own
/// origin is its precursor's for a sandboxed one ([`self_origin`]); none (opaque) makes every
/// URL another origin's.
fn blocked_uri_for_report(page: &PageDom, violation: &Violation) -> String {
    let stripped = crate::csp_report::strip_blocked_url_for_report(&violation.blocked_url);
    if !matches!(violation.effective_directive.as_str(), "frame-src" | "object-src") {
        return stripped;
    }
    let Ok(url) = url::Url::parse(&stripped) else { return stripped };
    if !matches!(url.scheme(), "http" | "https") {
        return stripped;
    }
    let origin = url.origin().ascii_serialization();
    if self_origin(page).as_deref() == Some(origin.as_str()) {
        return stripped;
    }
    origin
}

/// The `connection-allowlist` report of `violation` (`{connection, disposition}`): to the
/// document's `ReportingObserver`s and, when the header named a `report-to` group, to its
/// endpoint. A worker's own violations are not reported (as CSP's).
fn report_connection_allowlist(page: &Rc<PageDom>, violation: &Violation) {
    let mut body = serde_json::Map::new();
    body.insert("connection".into(), violation.blocked_url.clone().into());
    body.insert("disposition".into(), violation.disposition.as_str().into());
    crate::reporting_store::queue_report_for_document(
        page,
        crate::reporting_store::ReportInput {
            report_type: "connection-allowlist",
            url: crate::csp_report::strip_url_for_report(&page.document_url()),
            body,
            destination: violation.report_to.clone(),
        },
    );
}

/// Sends the reports of `violations` found in the navigation response `response_url` (status
/// `status`) that never became a document: no event is fired anywhere (`frame-ancestors`). `page`
/// is the document that was in the frame, whose network sends them from the response's origin.
pub fn report_response_violations(
    page: &Rc<PageDom>,
    violations: &[Violation],
    response_url: &str,
    status: u16,
    reporting_headers: Option<&str>,
) {
    for violation in violations {
        let (mut report, targets) = report_parts(violation);
        report.url = response_url.to_owned();
        report.status_code = status;
        crate::csp_report::report_response_violation(page, &report, &targets, response_url, reporting_headers);
    }
}

/// What `crate::csp_report` sends for `violation`: the report's fields, and where the policy
/// sends it. Its URL and referrer are left empty, so they come from the document. The policy
/// parse already left a `<meta>` policy's `report-uri` out of `report_uris`.
pub(crate) fn report_parts(
    violation: &Violation,
) -> (crate::csp_report::Violation, crate::csp_report::ReportTargets) {
    let report = crate::csp_report::Violation {
        blocked: violation.blocked_url.clone(),
        effective_directive: violation.effective_directive.clone(),
        policy: violation.original_policy.clone(),
        report_only: violation.disposition == Disposition::Report,
        source_file: violation.source_file.clone(),
        sample: violation.sample.clone(),
        status_code: violation.status_code,
        line: violation.line,
        column: violation.column,
        eval_hash: violation.eval_hash.clone(),
        url_hash: violation.url_hash.clone(),
        ..Default::default()
    };
    let targets =
        crate::csp_report::ReportTargets { uris: violation.report_uris.clone(), group: violation.report_to.clone() };
    (report, targets)
}

/// Fires one violation now, in `s` (the realm of `page`'s document or worker).
pub fn dispatch(s: &Scope<'_>, page: &Rc<PageDom>, violation: &Violation, target: Option<NodeId>) -> JsResult<()> {
    let module = crate::trusted_types::MODULE.module(s, page)?;
    let fire = module
        .get_atom("dispatchViolation")?
        .as_object()
        .ok_or_else(|| JsError::Type("SecurityPolicyViolationEvent is unavailable".into()))?;
    // The element is the target while it is connected in this document: one moved to another
    // document since (a frame's, whose `Dom` this may be) is no longer this document's to name
    // (WPT securitypolicyviolation/targeting-for-inline-handler-on-main-frame-element-moved-to-subframe).
    let connected = target.filter(|node| {
        let dom = page.dom.borrow();
        dom.is_connected(*node).unwrap_or(false) && dom.node_document(*node).ok() == Some(page.document())
    });
    let at: Value<'_> = match connected {
        Some(node) => crate::node::wrap_node(s, page, node)?.value(),
        None => s.null(),
    };
    let init = s.object();
    init.set_atom("blockedURI", s.string(&violation.blocked_url))?;
    init.set_atom("effectiveDirective", s.string(&violation.effective_directive))?;
    // Chrome reports the effective directive as the violated one.
    init.set_atom("violatedDirective", s.string(&violation.effective_directive))?;
    init.set_atom("originalPolicy", s.string(&violation.original_policy))?;
    init.set_atom("sourceFile", s.string(&violation.source_file))?;
    init.set_atom("sample", s.string(&violation.sample))?;
    init.set_atom("disposition", s.string(violation.disposition.as_str()))?;
    init.set_atom("statusCode", s.number(f64::from(violation.status_code)))?;
    init.set_atom("lineNumber", s.number(f64::from(violation.line)))?;
    init.set_atom("columnNumber", s.number(f64::from(violation.column)))?;
    init.set_atom("evalHash", s.string(&violation.eval_hash))?;
    init.set_atom("urlHash", s.string(&violation.url_hash))?;
    // For document targets (not workers), construct the event and dispatch natively so no JS frame
    // sits on the stack during dispatch (allowing per-listener microtask checkpoints, e.g. shadow DOM retargeting).
    let has_document = s.global().get_atom("document").ok().is_some_and(|v| v.is_object());
    if has_document {
        if let Some(make) = module.get_atom("makeViolationEvent").ok().and_then(|v| v.as_object()) {
            let ev_val = make.call(None, &[init.value()])?;
            if let Some(ev) = s.unwrap::<crate::event::Event>(ev_val).map(|e| e.clone()) {
                ev.state.borrow_mut().is_trusted = true;
                let node = connected.unwrap_or_else(|| page.document());
                let key = pyro_dom::events::TargetKey::Node(node.index());
                let _ = crate::target::fire(page, key, &ev);
                return Ok(());
            }
        }
    }
    fire.call(None, &[at, init.value()])?;
    Ok(())
}

/// The CSP destination of a script fetch made by the engine for a module of `ty`.
pub fn module_dest(ty: pyro_js::ModuleType) -> RequestDest {
    match ty {
        // JSON and text modules: connect-src.
        pyro_js::ModuleType::Json | pyro_js::ModuleType::Text => RequestDest::Json,
        pyro_js::ModuleType::Css => RequestDest::Style,
        _ => RequestDest::Script,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn violation(source: PolicySource, report_uris: &[&str], report_to: Option<&str>) -> Violation {
        Violation {
            effective_directive: "img-src".into(),
            violated_directive: "default-src".into(),
            original_policy: "default-src 'none'; report-uri /r".into(),
            disposition: Disposition::Report,
            policy_source: source,
            blocked_url: "https://c.test/before-redirect.png".into(),
            checked_url: "https://d.test/after-redirect.png".into(),
            sample: String::new(),
            source_file: "https://a.test/s.js".into(),
            line: 4,
            column: 9,
            status_code: 200,
            report_uris: report_uris.iter().map(|u| u.to_string()).collect(),
            report_to: report_to.map(str::to_owned),
            eval_hash: String::new(),
            url_hash: String::new(),
        }
    }

    #[test]
    fn stack_frames_give_page_script_locations_only() {
        assert_eq!(
            parse_stack_frame("f@https://a.test/s.js:3:17"),
            Some(("https://a.test/s.js".to_owned(), 3, 17))
        );
        assert_eq!(parse_stack_frame("https://a.test/s.js:10:7"), Some(("https://a.test/s.js".to_owned(), 10, 7)));
        assert_eq!(
            parse_stack_frame("global code@data:text/javascript,%0Aeval(1):3:17"),
            Some(("data:text/javascript,%0Aeval(1)".to_owned(), 3, 17))
        );
        assert_eq!(parse_stack_frame("eval@[native code]"), None);
        assert_eq!(parse_stack_frame("eval code@"), None);
        assert_eq!(parse_stack_frame("canCompile@pyro://internal/trusted_types.js:333:7"), None);
        assert_eq!(parse_stack_frame("stack@lightpanda://internal/helpers.js:1:1"), None);
    }

    #[test]
    fn source_files_strip_as_chrome() {
        let cases = [
            ("http://dummy.test/script1.js", "http://dummy.test/script1.js"),
            ("https://dummy.test/script1.js#frag", "https://dummy.test/script1.js"),
            ("https://dummy.test/script1.js?query", "https://dummy.test/script1.js"),
            ("https://dummy.test:8080/script1.js", "https://dummy.test:8080/script1.js"),
            ("https://user:password@dummy.test/script1.js", "https://dummy.test/script1.js"),
            ("https://user@dummy.test/script1.js", "https://dummy.test/script1.js"),
            ("wss://dummy.test/script1.js", "wss://dummy.test/script1.js"),
            ("ws://dummy.test/script1.js", "ws://dummy.test/script1.js"),
            ("script2.js", ""),
            ("file:///temp/script3.js", "file"),
            ("webpack://node_modules/sample/script4.js", "webpack"),
            ("about:blank", "about"),
            ("about:custom", "about"),
            ("data:text/html;charset=utf8,<html></html>", "data"),
            ("blob:http://test.test/012345-6789-abcd-efab-0123456789", "blob"),
            ("javascript:void(0)", "javascript"),
        ];
        for (input, expected) in cases {
            assert_eq!(strip_source_file(input), expected, "{input}");
        }
    }

    #[test]
    fn blocked_uri_is_stripped_and_a_cross_origin_frame_keeps_only_its_origin() {
        let dom = Rc::new(std::cell::RefCell::new(pyro_dom::Dom::new()));
        let doc = dom.borrow_mut().create_document(pyro_dom::DocumentKind::Html, "https://a.test/page");
        let page = PageDom::new(dom, doc);
        let mut v = violation(PolicySource::Header, &[], None);
        let mut blocked = |directive: &str, url: &str| {
            v.effective_directive = directive.into();
            v.blocked_url = url.into();
            blocked_uri_for_report(&page, &v)
        };
        assert_eq!(blocked("img-src", "https://u:p@b.test/i.png?q#f"), "https://b.test/i.png?q");
        assert_eq!(blocked("media-src", "data:video/mp4;base64,AAAA"), "data");
        assert_eq!(blocked("media-src", "blob:https://a.test/1234"), "blob");
        assert_eq!(blocked("script-src", "inline"), "inline");
        assert_eq!(blocked("frame-src", "https://b.test:8443/x/y?q#f"), "https://b.test:8443");
        assert_eq!(blocked("object-src", "https://b.test/o"), "https://b.test");
        assert_eq!(blocked("frame-src", "https://a.test/x/y?q#f"), "https://a.test/x/y?q");
    }

    fn page_of(url: &str, html: &str, header_policy: &str) -> Rc<PageDom> {
        let dom: pyro_dom::parse::DomRef = Rc::new(std::cell::RefCell::new(pyro_dom::Dom::new()));
        let doc = pyro_dom::parse::parse_document(&dom, url, html);
        if !header_policy.is_empty() {
            dom.borrow_mut().set_trusted_types_policies(doc, header_policy, "").unwrap();
        }
        PageDom::new(dom, doc)
    }

    #[test]
    fn an_element_whose_start_tag_repeated_an_attribute_has_no_nonce() {
        let page = page_of(
            "https://a.test/page",
            "<!doctype html><body><script id=dup a a nonce=x></script><script id=ok a b nonce=x></script>",
            "script-src 'nonce-x'",
        );
        let (dup, ok) = {
            let dom = page.dom.borrow();
            (
                dom.get_element_by_id(page.document(), "dup").unwrap().unwrap(),
                dom.get_element_by_id(page.document(), "ok").unwrap().unwrap(),
            )
        };
        assert_eq!(element_nonce(&page, ok), "x");
        assert_eq!(element_nonce(&page, dup), "");
    }

    #[test]
    fn media_src_blocks_a_blob_url() {
        // The check `media.rs` `fetch_resource` runs for a blob: media resource.
        let page = page_of("https://a.test/page", "<!doctype html><body>", "media-src https://example.com");
        let media = |url: &str| {
            check_request(&page, CspRequest::new(url::Url::parse(url).unwrap(), RequestDest::Media), None).is_err()
        };
        assert!(media("blob:https://a.test/0a1b2c"));
        assert!(media("https://a.test/v.mp4"));
        assert!(!media("https://example.com/v.mp4"));
        let open = page_of("https://a.test/page", "<!doctype html><body>", "img-src 'none'");
        assert!(check_request(&open, CspRequest::new(url::Url::parse("blob:https://a.test/1").unwrap(), RequestDest::Media), None).is_ok());
    }

    #[test]
    fn report_parts_map_the_core_violation() {
        let (report, targets) = report_parts(&violation(PolicySource::Header, &["/r"], None));
        assert_eq!(report.blocked, "https://c.test/before-redirect.png");
        assert_eq!(report.effective_directive, "img-src");
        assert_eq!(report.policy, "default-src 'none'; report-uri /r");
        assert!(report.report_only);
        assert_eq!((report.source_file.as_str(), report.line, report.column), ("https://a.test/s.js", 4, 9));
        assert_eq!(report.status_code, 200);
        // The document fills these in at delivery.
        assert!(report.url.is_empty() && report.referrer.is_empty());
        assert_eq!(targets.uris, ["/r"]);
        assert_eq!(targets.group, None);
    }

    #[test]
    fn report_parts_keep_report_to_and_core_meta_filtering() {
        let (_, targets) = report_parts(&violation(PolicySource::Header, &["/r"], Some("g")));
        assert_eq!(targets.group.as_deref(), Some("g"));
        // A <meta> policy reaches here with no report-uri (Policy::parse dropped it).
        let (_, targets) = report_parts(&violation(PolicySource::Meta, &[], Some("g")));
        assert!(targets.uris.is_empty());
        assert_eq!(targets.group.as_deref(), Some("g"));
    }

    /// A worker script response's CSP header with a non-ASCII byte still applies (Latin-1, as any
    /// header value): dropping it would give the worker no policy.
    #[test]
    fn response_policies_keep_values_with_non_ascii_bytes() {
        use pyro_net::http::{HeaderMap, HeaderValue};
        let mut headers = HeaderMap::new();
        headers.append("content-security-policy", HeaderValue::from_bytes(b"script-src 'self'; report-uri /r\xE9").unwrap());
        headers.append("content-security-policy", HeaderValue::from_static("default-src 'none'"));
        headers.append("content-security-policy-report-only", HeaderValue::from_static("img-src 'none'"));
        let (enforce, report_only) = response_policies(&headers);
        assert_eq!(enforce, "script-src 'self'; report-uri /r\u{e9},default-src 'none'");
        assert_eq!(report_only, "img-src 'none'");
        assert_eq!(response_policies(&HeaderMap::new()), (String::new(), String::new()));
    }

    #[test]
    fn handler_location_override_nests_and_restores() {
        let at = SourceLocation { source_file: "https://a.test/".into(), line: 10, column: 5 };
        assert_eq!(HANDLER_LOCATION.with(|l| l.borrow().clone()), None);
        with_handler_location(Some(at.clone()), || {
            assert_eq!(HANDLER_LOCATION.with(|l| l.borrow().clone()), Some(Some(at.clone())));
            with_handler_location(None, || {
                assert_eq!(HANDLER_LOCATION.with(|l| l.borrow().clone()), Some(None));
            });
            assert_eq!(HANDLER_LOCATION.with(|l| l.borrow().clone()), Some(Some(at.clone())));
        });
        assert_eq!(HANDLER_LOCATION.with(|l| l.borrow().clone()), None);
    }

    #[test]
    fn located_violations_carry_the_location() {
        let mut list = PolicyList::for_origin(Some("https://a.test"));
        list.add("script-src 'none'", PolicySource::Header, Disposition::Enforce);
        let mut outcome = list.eval_check("1");
        assert_eq!(outcome.violations.len(), 1);
        let at = SourceLocation { source_file: "https://a.test/s.js".into(), line: 3, column: 17 };
        locate(&mut outcome.violations, Some(&at));
        let v = &outcome.violations[0];
        assert_eq!((v.source_file.as_str(), v.line, v.column), ("https://a.test/s.js", 3, 17));
        let mut unlocated = list.eval_check("1");
        locate(&mut unlocated.violations, None);
        let v = &unlocated.violations[0];
        assert_eq!((v.source_file.as_str(), v.line, v.column), ("", 0, 0));
    }

    #[test]
    fn eval_source_url_directives_parse() {
        let script = "\n      eval('');\n      //# sourceURL=https://dummy.test/script1.js\n    ";
        assert_eq!(parse_source_url(script).as_deref(), Some("https://dummy.test/script1.js"));
        assert_eq!(parse_source_url("eval('');\n//@ sourceURL=script2.js"), Some("script2.js".to_owned()));
        assert_eq!(parse_source_url("eval('');"), None);
    }

    #[test]
    fn running_location_uses_registered_eval_source_url() {
        let engine = pyro_js::Engine::new().unwrap();
        let realm = engine.create_realm(Default::default()).unwrap();
        let scope = realm.scope().unwrap();
        let probe = scope.function("probe", |s, _, _| {
            Ok(match SourceLocation::running(s) {
                Some(loc) => s.string(&loc.source_file),
                None => s.null(),
            })
        }).unwrap();
        let code_for_eval = scope.function("codeForEval", |s, _, a| {
            let text = crate::util::dom_string(a.get(0))?;
            note_eval_source_url(s, &text);
            Ok(s.string(&text))
        }).unwrap();
        let can_compile = scope.function("canCompile", |s, _, _| Ok(s.boolean(true))).unwrap();
        scope.set_compile_strings_hooks(code_for_eval, can_compile);
        scope.global().set_atom("probe", probe.value()).unwrap();
        let res = scope.eval("eval({ toString: () => 'probe();\\n//# sourceURL=https://dummy.test/script1.js' });", Some("https://doc.test/page.html"), 1).unwrap();
        assert_eq!(res.to_string().unwrap(), "https://dummy.test/script1.js");
    }
}

#[cfg(test)]
mod nonceable_tests {
    use super::holds_markup;

    /// content-security-policy/script-src/non-nonceable-elements{,-attr-name}.html: `<script`,
    /// `<style` and `<link` anywhere in a name or value, any ASCII case.
    #[test]
    fn markup_in_attribute_text() {
        for text in ["<script", "<sCRIpt", "<stYlE", "<LinK", "aaa<sCripTbb", "aa<sTylEbbb", "cc<lInKddd"] {
            assert!(holds_markup(text), "{text}");
        }
        for text in ["", "secret-script", "a < b", "<scrip", "<lin k", "script", "link"] {
            assert!(!holds_markup(text), "{text}");
        }
    }
}

/// [`crate::thread_state::reset_thread`]'s part: [`with_handler_location`] restores the slot when
/// it returns, so outside of a call it is empty.
pub(crate) fn thread_leftover() -> Option<&'static str> {
    HANDLER_LOCATION.with(|l| l.borrow().is_some()).then_some("csp::HANDLER_LOCATION")
}
