//! Integrity Policy (W3C SRI "Integrity Policy"): the `Integrity-Policy` and
//! `Integrity-Policy-Report-Only` response headers of a document. A policy names the request
//! destinations that must carry integrity metadata; a script request of the document that would run
//! without a valid hash, or in `no-cors` mode (where the hash could not be checked), is a network
//! error under the enforced header and an `integrity-violation` report under both.
//!
//! The headers are Structured Field dictionaries:
//! `blocked-destinations=(script), sources=(inline), endpoints=(name ...)`.
//!
//! - Only `script` is a known destination (Chrome's); any other token is ignored, so a policy with
//!   no known destination has no effect, and so does one whose `sources` has no `inline` (the only
//!   source). A header that is not a valid dictionary, or whose members have the wrong shape
//!   (`blocked-destinations=script`, strings in the list), makes no policy: nothing is blocked
//!   because of a header nobody can read. A `sources` that is not a list is read as absent
//!   (`inline`), so a malformed member never turns enforcement off.
//! - `data:`, `blob:` and `about:` requests are exempt (they cannot be fetched cross-origin and the
//!   embedder's own bytes are not a network resource).
//! - Reports (`integrity-violation`: `documentURL`, `blockedURL`, `destination`, `reportOnly`) go to
//!   the document's `ReportingObserver`s once, and to each named `Reporting-Endpoints` endpoint.
//!   The enforced header's report is queued before the report-only header's.
//!
//! Only the document's own script requests are checked (classic and module, including imports);
//! workers and `<link rel=preload>` requests are not. Stylesheets are not a known destination.
//! The decision is made in the loader, natively, from the document's policy container: nothing in
//! it is readable or replaceable by page script. Each document stores the policy next to its
//! `Connection-Allowlist`; a document with none pays one empty-slot test per script request.

use std::rc::Rc;

use serde_json::Map;

use crate::page::PageDom;

/// One parsed header: it applies to scripts (the only destination).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Directive {
    /// `script` is listed in `blocked-destinations`.
    pub scripts: bool,
    /// `style` is listed in `blocked-destinations`.
    pub styles: bool,
    /// The `Reporting-Endpoints` names in `endpoints`, in order.
    pub endpoints: Vec<String>,
}

/// A document's two headers; `None`: absent or without effect.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IntegrityPolicy {
    pub enforce: Option<Directive>,
    pub report_only: Option<Directive>,
}

impl IntegrityPolicy {
    /// The policy of the two headers' values (a header's lines joined by `, `); `None` when
    /// neither has an effect.
    pub fn from_headers(enforce: Option<&str>, report_only: Option<&str>) -> Option<IntegrityPolicy> {
        let policy = IntegrityPolicy {
            enforce: enforce.and_then(Directive::parse),
            report_only: report_only.and_then(Directive::parse),
        };
        (policy.enforce.is_some() || policy.report_only.is_some()).then_some(policy)
    }
}

/// The items of the inner-list member `name` (`None`: absent, or not an inner list).
fn member_tokens<'a>(members: &'a [(String, Option<Vec<Option<String>>>)], name: &str) -> Option<&'a Vec<Option<String>>> {
    members.iter().find(|(key, _)| key == name).and_then(|(_, items)| items.as_ref())
}

impl Directive {
    /// "Parse an integrity policy from a header": `None` for a header that blocks nothing.
    pub fn parse(value: &str) -> Option<Directive> {
        let members = crate::signature_sri::dictionary_token_lists(value)?;
        let tokens = |name: &str| member_tokens(&members, name).map(|items| items.iter().flatten().cloned().collect::<Vec<_>>());
        let Some(destinations) = tokens("blocked-destinations") else {
            return None;
        };
        let scripts = destinations.iter().any(|t| t == "script");
        let styles = destinations.iter().any(|t| t == "style");
        if !scripts && !styles {
            return None;
        }
        if tokens("sources").is_some_and(|t| !t.iter().any(|t| t == "inline")) {
            return None;
        }
        Some(Directive { scripts, styles, endpoints: tokens("endpoints").unwrap_or_default() })
    }

    /// Whether a script request of `url` violates this directive: `integrity` is its integrity
    /// metadata, `cors` whether its mode is `cors` (a `no-cors` response is opaque, so its hash
    /// cannot be checked). Valid metadata is a recognized hash (`sha256`/`sha384`/`sha512`) or an
    /// Ed25519 key (Signature-Based SRI); unknown algorithms are not metadata.
    fn violated_by(&self, url: &url::Url, integrity: &str, cors: bool) -> bool {
        if matches!(url.scheme(), "data" | "blob" | "about") {
            return false;
        }
        let valid = !crate::sri::is_empty(integrity) || !crate::signature_sri::parse_keys(integrity).is_empty();
        !cors || !valid
    }
}

fn blocks_destination(
    page: &Rc<PageDom>,
    url: &str,
    integrity: &str,
    cors: bool,
    destination: &'static str,
    applies: impl Fn(&Directive) -> bool,
) -> bool {
    let Some(policy) = page.integrity_policy() else { return false };
    // A URL that does not parse was never fetchable; it must not be a way around the policy.
    let Ok(parsed) = url::Url::parse(url) else {
        return policy.enforce.as_ref().is_some_and(&applies);
    };
    let mut blocked = false;
    if let Some(directive) = policy.enforce.as_ref().filter(|d| applies(d) && d.violated_by(&parsed, integrity, cors)) {
        report(page, directive, url, destination, false);
        blocked = true;
    }
    if let Some(directive) = policy.report_only.as_ref().filter(|d| applies(d) && d.violated_by(&parsed, integrity, cors)) {
        report(page, directive, url, destination, true);
    }
    blocked
}

/// Whether `page`'s document's Integrity Policy blocks a script request of `url` (`integrity`: its
/// metadata, `cors`: its mode). Violations are reported, from the enforced header and then the
/// report-only one. False at the cost of one test when the document has no policy.
pub fn blocks_script(page: &Rc<PageDom>, url: &str, integrity: &str, cors: bool) -> bool {
    blocks_destination(page, url, integrity, cors, "script", |d| d.scripts)
}

/// [`blocks_script`] for a stylesheet request (destination `"style"`).
pub fn blocks_style(page: &Rc<PageDom>, url: &str, integrity: &str, cors: bool) -> bool {
    blocks_destination(page, url, integrity, cors, "style", |d| d.styles)
}

/// [`blocks_script`] for an import. Under a report-only policy an import the document's module map
/// already holds (a modulepreload fetched and reported the URL) is no request of its own and reports
/// nothing, as Chrome; under an enforced policy it is always decided, since the map's entry may have been
/// preloaded with a hash the importer does not have.
pub fn blocks_import(page: &Rc<PageDom>, url: &str, integrity: &str, in_map: bool) -> bool {
    if in_map && page.integrity_policy().is_some_and(|policy| policy.enforce.is_none()) {
        return false;
    }
    blocks_script(page, url, integrity, true)
}

/// The `integrity-violation` report of one violation: to the document's observers with the first
/// endpoint (or none), and to each further endpoint on its own.
fn report(page: &Rc<PageDom>, directive: &Directive, blocked_url: &str, destination: &str, report_only: bool) {
    let document = crate::csp_report::strip_url_for_report(&page.document_url());
    let mut body = Map::new();
    body.insert("documentURL".into(), document.clone().into());
    body.insert("blockedURL".into(), crate::csp_report::strip_url_for_report(blocked_url).into());
    body.insert("destination".into(), destination.into());
    body.insert("reportOnly".into(), report_only.into());
    let input = |destination: Option<String>| crate::reporting_store::ReportInput {
        report_type: "integrity-violation",
        url: document.clone(),
        body: body.clone(),
        destination,
    };
    let mut endpoints = directive.endpoints.iter();
    crate::reporting_store::queue_report_for_document(page, input(endpoints.next().cloned()));
    for endpoint in endpoints {
        crate::reporting_store::queue_endpoint_report(page, input(Some(endpoint.clone())));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(value: &str) -> Option<Directive> {
        Directive::parse(value)
    }

    #[test]
    fn only_a_readable_script_policy_has_an_effect() {
        assert!(parse("blocked-destinations=(script)").is_some());
        assert!(parse("blocked-destinations=(script), sources=(inline)").is_some());
        assert!(parse("blocked-destinations=(script style)").is_some());
        assert!(parse("").is_none());
        assert!(parse("blocked-destinations=script").is_none());
        assert!(parse("blocked-destinations=(\"script\")").is_none());
        assert!(parse("blocked-destinations=('script')").is_none());
        assert!(parse("blocked-destinations=(script").is_none());
        assert!(parse("blocked-destinations=(script,style)").is_none());
        let style_only = parse("blocked-destinations=(style)").unwrap();
        assert!(!style_only.scripts && style_only.styles);
        assert!(parse("blocked-destinations=(image)").is_none());
        assert!(parse("blocked-destinations=(script), sources=(telepathy)").is_none());
        assert!(parse("blocked-destinations=(script), sources=(invalid").is_none());
        // A malformed `sources` is read as absent: enforcement stays on.
        assert!(parse("blocked-destinations=(script), sources=inline").is_some());
    }

    #[test]
    fn endpoints_are_the_listed_tokens() {
        let d = parse("blocked-destinations=(script), endpoints=(a b)").unwrap();
        assert_eq!(d.endpoints, vec!["a".to_owned(), "b".to_owned()]);
        assert!(parse("blocked-destinations=(script)").unwrap().endpoints.is_empty());
    }

    #[test]
    fn a_script_needs_a_valid_hash_and_cors() {
        let d = parse("blocked-destinations=(script)").unwrap();
        let remote = url::Url::parse("https://a.test/x.js").unwrap();
        let hash = "sha384-tqyFpeo21WFM8HDeUtLqH20GUq/q3D1R6mqTzW3RtyTZ3dAYZJhC1wUcnkgOE2ak";
        assert!(d.violated_by(&remote, "", true));
        assert!(d.violated_by(&remote, "foobar-AAAAAAAAAAAAAAAAAAAa", true));
        assert!(d.violated_by(&remote, hash, false));
        assert!(!d.violated_by(&remote, hash, true));
        for exempt in ["data:text/javascript,1", "blob:https://a.test/1", "about:blank"] {
            assert!(!d.violated_by(&url::Url::parse(exempt).unwrap(), "", false));
        }
    }

    #[test]
    fn two_headers_make_one_policy() {
        assert!(IntegrityPolicy::from_headers(None, None).is_none());
        assert!(IntegrityPolicy::from_headers(Some("x"), Some("blocked-destinations=(image)")).is_none());
        let style_ro = IntegrityPolicy::from_headers(Some("x"), Some("blocked-destinations=(style)")).unwrap();
        assert!(style_ro.enforce.is_none() && style_ro.report_only.as_ref().is_some_and(|d| !d.scripts && d.styles));
        let both = IntegrityPolicy::from_headers(Some("blocked-destinations=(script)"), Some("blocked-destinations=(script)")).unwrap();
        assert!(both.enforce.is_some() && both.report_only.is_some());
    }
}
