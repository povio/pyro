//! The Permissions Policy engine (https://w3c.github.io/webappsec-permissions-policy/): which
//! policy-controlled features a document may use, and the one question every gate asks,
//! [`feature_allowed`].
//!
//! A document's policy has two parts (Permissions Policy "is feature enabled in document for
//! origin"):
//! - the *inherited policy*: for a child frame, whether its parent document's declared policy
//!   allows the child's origin, and its container's policy (the iframe's `allow` attribute, or the
//!   legacy `allowfullscreen` / `allowpaymentrequest` attributes) allows it (else the feature's
//!   default allowlist). pyro-browser computes it when it makes the document ([`inherit`]);
//! - the *declared policy*: the `Permissions-Policy` response header (a structured-field
//!   dictionary, [`parse_header`]); `Permissions-Policy-Report-Only` declares a policy that is only
//!   reported. The loader hands both to [`PageDom::set_permissions_policy_headers`] when it commits
//!   the document.
//!
//! The legacy `Feature-Policy` header is not read: Chrome ignores it (WPT
//! permissions-policy/historical-feature-policy-header.html), and `document.featurePolicy` does not
//! exist. A gate that refuses (or that report-only would refuse) calls [`check_feature`], which
//! also queues the `permissions-policy-violation` report (`crate::reporting_store`) to the
//! `report-to` endpoint of the header's member for the feature, else `default`.

use std::collections::HashMap;
use std::rc::Rc;

use pyro_dom::NodeId;
use pyro_js::{ClassDef, JsClass, JsError, JsResult, NoParent, Object, Scope, Value};
use serde_json::{Map, Value as Json};

use crate::node::NodeData;
use crate::page::PageDom;
use crate::reporting_store::{queue_report, ReportInput};
use crate::util::dom_string;

/// A policy-controlled feature's default allowlist.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DefaultAllowlist {
    /// `*`: every origin.
    Star,
    /// `'self'`: the document's own origin; a child frame at another origin needs its container to
    /// delegate it.
    SelfOrigin,
    /// Enabled in a top-level document, disabled in a child frame unless its container's `allow`
    /// names the feature (Chrome's `unload`).
    Delegated,
}

/// The features pyro knows (those a gate or a test names), with their default allowlists as Chrome
/// has them. A feature not here is not policy-controlled: [`feature_allowed`] says yes.
const FEATURES: &[(&str, DefaultAllowlist)] = {
    use DefaultAllowlist::{SelfOrigin, Star};
    &[
        ("accelerometer", SelfOrigin),
        ("ambient-light-sensor", SelfOrigin),
        ("autoplay", SelfOrigin),
        ("battery", SelfOrigin),
        ("bluetooth", SelfOrigin),
        ("camera", SelfOrigin),
        // Client Hints: delegation of the hints is the Accept-CH lane's; here a header or `allow` that refuses a hint
        // is honoured, and a document that declares nothing is not restricted (so `*` is the default).
        ("ch-ua", Star),
        ("ch-ua-mobile", Star),
        ("ch-ua-platform", Star),
        ("ch-ua-arch", Star),
        // UA Client Hints: `navigator.userAgentData.getHighEntropyValues()` beyond the low-entropy values.
        ("ch-ua-high-entropy-values", Star),
        ("ch-ua-bitness", Star),
        ("ch-ua-full-version", Star),
        ("ch-ua-full-version-list", Star),
        ("ch-ua-model", Star),
        ("ch-ua-platform-version", Star),
        ("ch-ua-wow64", Star),
        ("ch-device-memory", Star),
        ("ch-downlink", Star),
        ("ch-dpr", Star),
        ("ch-ect", Star),
        ("ch-prefers-color-scheme", Star),
        ("ch-prefers-reduced-motion", Star),
        ("ch-prefers-reduced-transparency", Star),
        ("ch-rtt", Star),
        ("ch-viewport-height", Star),
        ("ch-viewport-width", Star),
        ("clipboard-read", SelfOrigin),
        ("clipboard-write", SelfOrigin),
        ("compute-pressure", SelfOrigin),
        ("cross-origin-isolated", SelfOrigin),
        ("deferred-fetch", SelfOrigin),
        ("deferred-fetch-minimal", Star),
        ("digital-credentials-create", SelfOrigin),
        ("digital-credentials-get", SelfOrigin),
        ("direct-sockets", SelfOrigin),
        ("direct-sockets-multicast", SelfOrigin),
        ("display-capture", SelfOrigin),
        ("encrypted-media", SelfOrigin),
        ("focus-without-user-activation", Star),
        ("fullscreen", SelfOrigin),
        ("gamepad", SelfOrigin),
        ("geolocation", SelfOrigin),
        ("gyroscope", SelfOrigin),
        ("hid", SelfOrigin),
        ("identity-credentials-get", SelfOrigin),
        ("idle-detection", SelfOrigin),
        ("keyboard-map", SelfOrigin),
        ("local-fonts", SelfOrigin),
        ("magnetometer", SelfOrigin),
        ("media-playback-while-not-visible", Star),
        ("microphone", SelfOrigin),
        ("midi", SelfOrigin),
        ("on-device-speech-recognition", SelfOrigin),
        ("payment", SelfOrigin),
        ("picture-in-picture", Star),
        ("private-state-token-issuance", Star),
        ("private-state-token-redemption", Star),
        ("publickey-credentials-create", SelfOrigin),
        ("publickey-credentials-get", SelfOrigin),
        ("screen-wake-lock", SelfOrigin),
        ("serial", SelfOrigin),
        ("storage-access", Star),
        ("sub-apps", SelfOrigin),
        ("sync-xhr", Star),
        ("tools", SelfOrigin),
        ("unload", Star),
        ("usb", SelfOrigin),
        ("vertical-scroll", Star),
        ("web-share", SelfOrigin),
        ("webnn", SelfOrigin),
        ("xr-spatial-tracking", SelfOrigin),
        ("speaker-selection", SelfOrigin),
        ("decision-model", SelfOrigin),
        ("language-detector", SelfOrigin),
        ("language-model", SelfOrigin),
        ("proofreader", SelfOrigin),
        ("rewriter", SelfOrigin),
        ("semantic-embedder", SelfOrigin),
        ("summarizer", SelfOrigin),
        ("translator", SelfOrigin),
        ("writer", SelfOrigin),
    ]
};

fn feature(name: &str) -> Option<(&'static str, DefaultAllowlist)> {
    FEATURES.iter().copied().find(|(n, _)| *n == name)
}

/// An allowlist: `*`, `self`, and the origins (ASCII serializations) a header member names.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Allowlist {
    star: bool,
    self_origin: bool,
    origins: Vec<String>,
}

impl Allowlist {
    /// Whether the allowlist matches `origin` (`None`: opaque, which only `*` and, for the document
    /// itself (`own`), `self` match) for a document at `doc_origin`.
    fn matches(&self, origin: Option<&str>, doc_origin: Option<&str>, own: bool) -> bool {
        if self.star || (self.self_origin && (own || (origin.is_some() && origin == doc_origin))) {
            return true;
        }
        origin.is_some_and(|o| self.origins.iter().any(|x| origin_matches(x, o)))
    }
}

fn origin_matches(pattern: &str, target: &str) -> bool {
    if pattern == target {
        return true;
    }
    if let Some(p_scheme) = pattern.strip_suffix(':') {
        return target.split_once("://").is_some_and(|(t_scheme, _)| t_scheme == p_scheme);
    }
    let Some((p_scheme, p_rest)) = pattern.split_once("://") else {
        return false;
    };
    let Some((t_scheme, t_rest)) = target.split_once("://") else {
        return false;
    };
    if p_scheme != t_scheme {
        return false;
    }
    let (p_host, p_port) = p_rest.split_once(':').unwrap_or((p_rest, ""));
    let (t_host, t_port) = t_rest.split_once(':').unwrap_or((t_rest, ""));
    let port_ok = p_port == "*" || p_port == t_port;
    let host_ok = if p_host == "*" {
        true
    } else if let Some(suffix) = p_host.strip_prefix("*.") {
        t_host.len() > suffix.len() + 1
            && t_host.ends_with(suffix)
            && t_host.as_bytes()[t_host.len() - suffix.len() - 1] == b'.'
    } else {
        p_host == t_host
    };
    port_ok && host_ok
}

fn valid_header_origin_host(host: &str) -> bool {
    if !host.contains('*') || host == "*" {
        return true;
    }
    host.strip_prefix("*.")
        .is_some_and(|rest| !rest.is_empty() && !rest.starts_with('.') && !rest.contains('*'))
}

/// One member of a policy header.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Declared {
    allowlist: Allowlist,
    /// The member's `report-to` parameter: the endpoint its violations go to.
    report_to: Option<String>,
}

/// A document's permissions policy.
#[derive(Clone, Debug, Default)]
pub struct PermissionsPolicy {
    /// The document's origin (ASCII serialization); `None` when opaque.
    origin: Option<String>,
    /// The top-level document's origin (ASCII serialization), inherited by nested frames for
    /// Client Hints delegation.
    top_origin: Option<String>,
    /// Features the inherited policy disables.
    disabled: Vec<&'static str>,
    /// Features the container's `allow` attribute delegated to this document by name (not by a
    /// feature's default allowlist): a permission element in a frame needs it
    /// ([`feature_delegated`]).
    delegated: Vec<&'static str>,
    /// The `Permissions-Policy` header's members.
    declared: HashMap<String, Declared>,
    /// The `Permissions-Policy-Report-Only` header's members.
    report_only: HashMap<String, Declared>,
    /// Whether an ancestor policy or explicit container `allow` disabled `"unload"`.
    unload_explicitly_disabled: bool,
}

/// What a gate learned about a use of `feature`.
struct Verdict {
    allowed: bool,
    /// `Some((disposition, report-to))`: the use violates the enforced (`enforce`) or the
    /// report-only (`report`) policy.
    violation: Option<(&'static str, Option<String>)>,
}

impl PermissionsPolicy {
    /// The policy of a top-level document at `origin`: nothing inherited.
    pub fn top_level(origin: Option<String>) -> Self {
        Self { top_origin: origin.clone(), origin, ..Self::default() }
    }

    pub(crate) fn disabled_features(&self) -> &[&'static str] {
        &self.disabled
    }

    /// "Is feature enabled in document for origin" for the document's own origin.
    fn enabled(&self, name: &str) -> bool {
        let Some((name, _)) = feature(name) else { return true };
        if self.disabled.contains(&name) {
            return false;
        }
        self.declared.get(name).map_or(true, |d| d.allowlist.matches(self.origin.as_deref(), self.origin.as_deref(), true))
    }

    /// "Is feature enabled in document for origin" for the document's own origin (for JS API:
    /// unsupported features return `false`, and an optional origin tests delegation to that origin).
    fn allows_feature_js(&self, name: &str, origin_arg: Option<&str>) -> bool {
        let Some((name, default)) = feature(name) else { return false };
        if self.disabled.contains(&name) {
            return false;
        }
        let target: Option<String> = match origin_arg {
            None => return self.declared.get(name).map_or(true, |d| d.allowlist.matches(self.origin.as_deref(), self.origin.as_deref(), true)),
            Some(s) => {
                let Ok(url) = url::Url::parse(s) else { return false };
                let o = url.origin();
                o.is_tuple().then(|| o.ascii_serialization())
            }
        };
        match self.declared.get(name) {
            Some(d) => d.allowlist.matches(target.as_deref(), self.origin.as_deref(), false),
            None => match default {
                DefaultAllowlist::Star => true,
                DefaultAllowlist::SelfOrigin | DefaultAllowlist::Delegated => {
                    self.origin.is_some() && self.origin.as_deref() == target.as_deref()
                }
            },
        }
    }

    fn allowed_features(&self) -> Vec<&'static str> {
        FEATURES.iter().map(|&(name, _)| name).filter(|&name| self.allows_feature_js(name, None)).collect()
    }

    fn get_allowlist_for_feature(&self, name: &str) -> Vec<String> {
        let Some((name, default)) = feature(name) else { return Vec::new() };
        if self.disabled.contains(&name) {
            return Vec::new();
        }
        if let Some(d) = self.declared.get(name) {
            if d.allowlist.star {
                return vec!["*".to_owned()];
            }
            let mut out = Vec::new();
            if d.allowlist.self_origin {
                if let Some(o) = &self.origin {
                    out.push(o.clone());
                }
            }
            for o in &d.allowlist.origins {
                if !out.contains(o) {
                    out.push(o.clone());
                }
            }
            out.sort();
            return out;
        }
        match default {
            DefaultAllowlist::Star => vec!["*".to_owned()],
            DefaultAllowlist::SelfOrigin | DefaultAllowlist::Delegated => self.origin.clone().into_iter().collect(),
        }
    }

    fn verdict(&self, name: &str) -> Verdict {
        if !self.enabled(name) {
            let report_to = self.declared.get(name).and_then(|d| d.report_to.clone());
            return Verdict { allowed: false, violation: Some(("enforce", report_to)) };
        }
        // Report-only: reported only for a use the enforced policy allows (Chrome).
        let violation = self
            .report_only
            .get(name)
            .filter(|d| !d.allowlist.matches(self.origin.as_deref(), self.origin.as_deref(), true))
            .map(|d| ("report", d.report_to.clone()));
        Verdict { allowed: true, violation }
    }
}

/// A frame container's policy inputs, as pyro-browser captured them when the navigation began.
pub struct Container<'a> {
    /// The `allowfullscreen` attribute (alias of `allow="fullscreen *"`).
    pub allowfullscreen: bool,
    /// The `allowpaymentrequest` attribute (alias of `allow="payment *"`).
    pub allowpaymentrequest: bool,
    pub allow: Option<&'a str>,
    /// The container document's origin, `None` when opaque.
    pub parent_origin: Option<&'a str>,
    /// Permissions Policy "declared origin" of the container: what `'src'` stands for.
    pub declared_origin: Option<&'a str>,
    /// The container is sandboxed without `allow-same-origin`: its documents have opaque origins,
    /// and `'src'` matches only one that was loaded from the `src` URL's origin
    /// ([`Container::sandbox_src_origin`] against [`Container::child_precursor`]), which Chrome
    /// compares through the opaque origin's precursor.
    pub sandboxed: bool,
    /// For a sandboxed container: the origin of its `src` URL (a `srcdoc` frame's: its parent's).
    pub sandbox_src_origin: Option<&'a str>,
    /// The origin of the URL the child document was loaded from, whatever its own (opaque) origin.
    pub child_precursor: Option<&'a str>,
    /// The container had a non-empty `src` attribute whose URL has an opaque origin (e.g. `data:`).
    pub opaque_src: bool,
}

/// Permissions Policy "define an inherited policy for feature in container at origin", for every
/// known feature: the policy a child document at `child_origin` starts with, in `container`, whose
/// document is `parent`.
pub fn inherit(parent: &PageDom, container: &Container<'_>, child_origin: Option<&str>) -> PermissionsPolicy {
    let parent_policy = parent.permissions_policy.borrow();
    let src_in_sandbox = if container.sandboxed {
        Some(child_origin.is_none() && container.sandbox_src_origin.is_some() && container.sandbox_src_origin == container.child_precursor)
    } else if container.opaque_src && container.declared_origin.is_none() {
        Some(child_origin.is_none())
    } else {
        None
    };
    let mut disabled = Vec::new();
    let mut delegated = Vec::new();
    for &(name, default) in FEATURES {
        // The parent document must enable the feature for its own origin and, when its header
        // declares the feature, for the child's origin ('self' is the parent's origin).
        let parent_allows = parent_policy.enabled(name)
            && parent_policy
                .declared
                .get(name)
                .map_or(true, |d| d.allowlist.matches(child_origin, parent_policy.origin.as_deref(), false));
        let container_allows = match container_allows_in(
            name,
            container.allow,
            container.parent_origin,
            container.declared_origin,
            child_origin,
            src_in_sandbox,
        ) {
            Some(allowed) => allowed,
            None => match name {
                "fullscreen" if container.allowfullscreen => true,
                "payment" if container.allowpaymentrequest => true,
                // Autoplay's declared policy (`Permissions-Policy: autoplay=*`) delegates to
                // child frames even when the container omits `allow="autoplay"`.
                "autoplay" if parent_policy.declared.contains_key("autoplay") => true,
                _ => match default {
                    DefaultAllowlist::Star => true,
                    DefaultAllowlist::SelfOrigin => {
                        container.parent_origin.is_some()
                            && container.parent_origin == child_origin
                            && container.declared_origin.is_none_or(|d| Some(d) == child_origin)
                    }
                    DefaultAllowlist::Delegated => false,
                },
            },
        };
        if !(parent_allows && container_allows) {
            disabled.push(name);
        } else if container.allow.is_some_and(|allow| {
            allow.split(';').any(|directive| directive.split_ascii_whitespace().next() == Some(name))
        }) {
            delegated.push(name);
        }
    }
    let unload_explicitly_disabled = explicit_unload_disabled(
        &parent_policy,
        parent_policy.origin.as_deref(),
        child_origin,
        container_allows_in(
            "unload",
            container.allow,
            container.parent_origin,
            container.declared_origin,
            child_origin,
            src_in_sandbox,
        ),
    );
    PermissionsPolicy {
        origin: child_origin.map(str::to_owned),
        top_origin: parent_policy.top_origin.clone(),
        disabled,
        delegated,
        unload_explicitly_disabled,
        ..PermissionsPolicy::default()
    }
}

/// Computes the inherited permissions policy for a `SharedWorker` constructed by `parent` at
/// `worker_url` with `SharedWorkerOptions.allow`. Returns `Err(())` if `allow` requests
/// delegating a feature to the worker's origin that `parent`'s policy forbids.
pub(crate) fn shared_worker_policy(
    parent: &PageDom,
    worker_url: &pyro_net::Url,
    allow: Option<&str>,
) -> Result<PermissionsPolicy, ()> {
    shared_worker_policy_from(&parent.permissions_policy.borrow(), worker_url, allow)
}

fn shared_worker_policy_from(
    parent_policy: &PermissionsPolicy,
    worker_url: &pyro_net::Url,
    allow: Option<&str>,
) -> Result<PermissionsPolicy, ()> {
    let worker_origin = worker_url.origin();
    let child_origin = worker_origin.is_tuple().then(|| worker_origin.ascii_serialization());
    let src_in_sandbox = (worker_url.scheme() == "data").then_some(child_origin.is_none());
    let parent_origin = parent_policy.origin.as_deref();
    let allow_str = allow.unwrap_or("");
    let mut disabled = Vec::new();
    for &(name, default) in FEATURES {
        let parent_allows = parent_policy.enabled(name)
            && parent_policy
                .declared
                .get(name)
                .map_or(true, |d| d.allowlist.matches(child_origin.as_deref(), parent_origin, false));
        match container_allows_in(
            name,
            Some(allow_str),
            parent_origin,
            child_origin.as_deref(),
            child_origin.as_deref(),
            src_in_sandbox,
        ) {
            Some(true) if !parent_allows => return Err(()),
            Some(true) => {}
            Some(false) => disabled.push(name),
            None if parent_allows && default == DefaultAllowlist::Star => {}
            None => disabled.push(name),
        }
    }
    Ok(PermissionsPolicy {
        origin: child_origin,
        top_origin: parent_policy.top_origin.clone(),
        disabled,
        ..PermissionsPolicy::default()
    })
}

fn explicit_unload_disabled(
    parent_policy: &PermissionsPolicy,
    parent_origin: Option<&str>,
    child_origin: Option<&str>,
    container_allows: Option<bool>,
) -> bool {
    let parent_allows = !parent_policy.unload_explicitly_disabled
        && parent_policy.declared.get("unload").map_or(true, |d| {
            d.allowlist.matches(parent_origin, parent_origin, true)
                && d.allowlist.matches(child_origin, parent_origin, false)
        });
    !parent_allows || container_allows.is_some_and(|allowed| !allowed)
}

/// Emits `potential-permissions-policy-violation` reports on `parent` for any feature explicitly
/// enabled by the container's `allow` attribute for `child_origin` that `parent`'s enforced or
/// report-only permissions policy disallows.
pub fn report_potential_violations(
    parent: &Rc<PageDom>,
    allow_attr: &str,
    src_attr: Option<&str>,
    container: &Container<'_>,
    child_origin: Option<&str>,
) {
    let parent_policy = parent.permissions_policy.borrow();
    let src_in_sandbox = if container.sandboxed {
        Some(child_origin.is_none() && container.sandbox_src_origin.is_some() && container.sandbox_src_origin == container.child_precursor)
    } else if container.opaque_src && container.declared_origin.is_none() {
        Some(child_origin.is_none())
    } else {
        None
    };
    let mut reports: Vec<(&'static str, &'static str, Option<String>)> = Vec::new();
    for &(name, _) in FEATURES {
        if container_allows_in(
            name,
            Some(allow_attr),
            container.parent_origin,
            container.declared_origin,
            child_origin,
            src_in_sandbox,
        ) != Some(true)
        {
            continue;
        }
        let parent_enforced_disallows = parent_policy.disabled.contains(&name)
            || parent_policy
                .declared
                .get(name)
                .is_some_and(|d| !d.allowlist.matches(child_origin, parent_policy.origin.as_deref(), false));
        if parent_enforced_disallows {
            let report_to = parent_policy.declared.get(name).and_then(|d| d.report_to.clone());
            reports.push((name, "enforce", report_to));
        } else if let Some(d) = parent_policy
            .report_only
            .get(name)
            .filter(|d| !d.allowlist.matches(child_origin, parent_policy.origin.as_deref(), false))
        {
            reports.push((name, "report", d.report_to.clone()));
        }
    }
    drop(parent_policy);
    if reports.is_empty() {
        return;
    }
    let url = crate::csp_report::strip_url_for_report(&parent.document_url());
    for (feature, disposition, destination) in reports {
        let mut body = Map::new();
        body.insert("featureId".into(), feature.into());
        body.insert("disposition".into(), disposition.into());
        body.insert("allowAttribute".into(), allow_attr.into());
        if let Some(src) = src_attr {
            body.insert("srcAttribute".into(), src.into());
        }
        queue_report(
            parent,
            None,
            ReportInput {
                report_type: "potential-permissions-policy-violation",
                url: url.clone(),
                body,
                destination,
            },
        );
    }
}

/// A frame container's `allow` attribute on `feature` for a child document at `child_origin`:
/// `Some(allowed)` when the attribute declares the feature (an allowlist of `*`, `'self'` (the
/// parent's origin), `'src'` (the container's declared origin, also the default with no tokens),
/// `'none'` and origins), `None` when it does not mention it.
pub fn container_allows(
    feature: &str,
    allow: Option<&str>,
    parent_origin: Option<&str>,
    declared_origin: Option<&str>,
    child_origin: Option<&str>,
) -> Option<bool> {
    container_allows_in(feature, allow, parent_origin, declared_origin, child_origin, None)
}

fn container_allows_in(
    feature: &str,
    allow: Option<&str>,
    parent_origin: Option<&str>,
    declared_origin: Option<&str>,
    child_origin: Option<&str>,
    src_in_sandbox: Option<bool>,
) -> Option<bool> {
    let same = |a: Option<&str>| a.is_some() && a == child_origin;
    // `'src'`: the frame's document must be at the origin the container delegated to (its `src`
    // URL's), not wherever a redirect or a later navigation took it. In a sandboxed container
    // the caller decided: its documents' origins are opaque (`src_in_sandbox`).
    let src = || src_in_sandbox.unwrap_or_else(|| same(declared_origin));
    let declared = allow.and_then(|allow| {
        allow.split(';').find_map(|directive| {
            let mut tokens = directive.split_ascii_whitespace();
            (tokens.next()? == feature).then(|| tokens.map(str::to_owned).collect::<Vec<_>>())
        })
    })?;
    Some(match declared {
        list if list.is_empty() => src(),
        list => list.iter().any(|t| match t.as_str() {
            "*" => true,
            "'self'" => same(parent_origin),
            "'src'" => src(),
            "'none'" => false,
            origin => same(Some(origin.trim_end_matches('/'))),
        }),
    })
}

/// The `Permissions-Policy` header value `value` (a structured-field dictionary of feature to
/// allowlist: `camera=()`, `geolocation=(self "https://a.test")`, `fullscreen=*`,
/// `camera=self;report-to=endpoint`). A member that does not parse is skipped; `src` and
/// unknown tokens in an allowlist are ignored; a feature named twice keeps the last.
fn parse_header(value: &str) -> HashMap<String, Declared> {
    let mut out = HashMap::new();
    for member in split_outside_strings(value, ',') {
        let member = member.trim();
        let Some((key, rest)) = member.split_once('=') else { continue };
        let key = key.trim();
        if key.is_empty() || !key.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'.' | b'*')) {
            continue;
        }
        let rest = rest.trim_start();
        // The member's value (a parenthesized inner list or a bare item), then its parameters.
        let (items, params) = if let Some(inner) = rest.strip_prefix('(') {
            let Some(end) = find_list_end(inner) else { continue };
            (split_whitespace_outside_strings(&inner[..end]), &inner[end + 1..])
        } else {
            let end = rest.find(';').unwrap_or(rest.len());
            let bare = rest[..end].trim();
            if bare.chars().any(char::is_whitespace) {
                continue;
            }
            (vec![bare.to_owned()], &rest[end..])
        };
        let mut allowlist = Allowlist::default();
        for item in items {
            // An item's own parameters are not read.
            let item = split_outside_strings(&item, ';').into_iter().next().unwrap_or("").trim();
            if let Some(quoted) = item.strip_prefix('"') {
                let Some(end) = quoted.find('"') else { continue };
                let raw = &quoted[..end];
                let parsed = if let Some(scheme) = raw.strip_suffix(':') {
                    (!scheme.is_empty()
                        && scheme.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.')))
                    .then(|| format!("{}:", scheme.to_ascii_lowercase()))
                } else if let Some(base) = raw.strip_suffix(":*") {
                    url::Url::parse(base).ok().and_then(|url| {
                        (url.origin().is_tuple()
                            && url.port().is_none()
                            && url.host_str().is_some_and(valid_header_origin_host))
                        .then(|| format!("{}:*", url.origin().ascii_serialization()))
                    })
                } else {
                    url::Url::parse(raw).ok().and_then(|url| {
                        let origin = url.origin();
                        (origin.is_tuple() && url.host_str().is_some_and(valid_header_origin_host))
                            .then(|| origin.ascii_serialization())
                    })
                };
                if let Some(s) = parsed {
                    if !allowlist.origins.contains(&s) {
                        allowlist.origins.push(s);
                    }
                }
            } else if item == "*" {
                allowlist.star = true;
            } else if item == "self" {
                allowlist.self_origin = true;
            }
        }
        let mut report_to = None;
        for param in split_outside_strings(params, ';').into_iter().skip(1) {
            if let Some((name, v)) = param.split_once('=') {
                if name.trim() == "report-to" {
                    let v = v.trim();
                    report_to = Some(v.strip_prefix('"').and_then(|q| q.strip_suffix('"')).unwrap_or(v).to_owned());
                }
            }
        }
        out.insert(key.to_owned(), Declared { allowlist, report_to });
    }
    out
}

/// The index of the `)` that ends an inner list whose text after `(` is `s`.
fn find_list_end(s: &str) -> Option<usize> {
    let mut in_string = false;
    for (i, c) in s.char_indices() {
        match c {
            '"' => in_string = !in_string,
            ')' if !in_string => return Some(i),
            _ => {}
        }
    }
    None
}

fn split_outside_strings(s: &str, separator: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let (mut start, mut in_string) = (0, false);
    for (i, c) in s.char_indices() {
        if c == '"' {
            in_string = !in_string;
        } else if c == separator && !in_string {
            parts.push(&s[start..i]);
            start = i + c.len_utf8();
        }
    }
    parts.push(&s[start..]);
    parts
}

fn split_whitespace_outside_strings(s: &str) -> Vec<String> {
    let mut items = Vec::new();
    let mut current = String::new();
    let mut in_string = false;
    for c in s.chars() {
        if c == '"' {
            in_string = !in_string;
        }
        if c.is_ascii_whitespace() && !in_string {
            if !current.is_empty() {
                items.push(std::mem::take(&mut current));
            }
        } else {
            current.push(c);
        }
    }
    if !current.is_empty() {
        items.push(current);
    }
    items
}

impl PageDom {
    /// The permissions policy the document starts with, as pyro-browser computed it when it made
    /// the document ([`inherit`], or [`PermissionsPolicy::top_level`]). Replaces any header policy.
    pub fn set_permissions_policy(&self, policy: PermissionsPolicy) {
        let disabled = !policy.enabled("vertical-scroll");
        *self.permissions_policy.borrow_mut() = policy;
        self.dom.borrow_mut().set_vertical_scroll_disabled(self.document(), disabled);
    }

    /// The document committed with these policy headers: the `Permissions-Policy` value, and after
    /// a newline the `Permissions-Policy-Report-Only` one (`None`: it had none). The inherited
    /// policy stays.
    pub fn set_permissions_policy_headers(&self, value: Option<&str>) {
        let (enforced, report_only) = match value {
            Some(v) => v.split_once('\n').unwrap_or((v, "")),
            None => ("", ""),
        };
        let disabled = {
            let mut policy = self.permissions_policy.borrow_mut();
            policy.declared = parse_header(enforced);
            policy.report_only = parse_header(report_only);
            !policy.enabled("vertical-scroll")
        };
        self.dom.borrow_mut().set_vertical_scroll_disabled(self.document(), disabled);
    }
}

/// Packs the two header values for [`PageDom::set_permissions_policy_headers`]; `None` when the
/// response had neither.
pub fn pack_headers(enforced: Option<String>, report_only: Option<String>) -> Option<String> {
    match (enforced, report_only) {
        (None, None) => None,
        (enforced, report_only) => Some(format!("{}\n{}", enforced.unwrap_or_default(), report_only.unwrap_or_default())),
    }
}

/// Whether `feature` is enabled in the document: its inherited policy and its `Permissions-Policy`
/// header both allow its own origin. The question every gate asks; it reports nothing (use
/// [`check_feature`] where the document is about to use the feature). A feature that is not
/// policy-controlled is enabled.
pub fn feature_allowed(page: &PageDom, feature: &str) -> bool {
    page.permissions_policy.borrow().enabled(feature)
}

/// Whether `feature` is enabled in the document and, for a document in a frame, that frame's
/// container named it in its `allow` attribute: a permission element asks the user for a
/// capability on the embedder's behalf, so a frame must be handed it explicitly, not just by the
/// feature's default allowlist (`camera` is allowed to same-origin frames by default).
pub(crate) fn feature_delegated(page: &PageDom, feature: &str) -> bool {
    let policy = page.permissions_policy.borrow();
    policy.enabled(feature) && (!page.is_child_frame() || policy.delegated.iter().any(|f| *f == feature))
}

/// The `ch-*` features of Client Hints this document's policy refuses its own origin, for the
/// `Accept-CH` hints its requests would carry (`None`: none refused).
pub(crate) fn denied_client_hints(page: &PageDom) -> Option<std::sync::Arc<Vec<String>>> {
    let policy = page.permissions_policy.borrow();
    let denied: Vec<String> =
        FEATURES.iter().map(|(name, _)| *name).filter(|name| name.starts_with("ch-") && !policy.enabled(name)).map(str::to_owned).collect();
    (!denied.is_empty()).then(|| std::sync::Arc::new(denied))
}

/// The Client Hints this top-level document's `Permissions-Policy` header delegates to other origins
/// (`ch-device-memory=*`, `ch-dpr=("https://b.test")`), for its requests to them (`None`: the header
/// names no `ch-*` feature, a nested frame's policy is its container's business, or the origin is opaque).
pub fn client_hint_delegation(page: &PageDom) -> Option<std::sync::Arc<pyro_net::HintDelegation>> {
    let policy = page.permissions_policy.borrow();
    if page.is_nested_frame() {
        let top_origin = policy.top_origin.clone()?;
        let own_origin = policy.origin.clone()?;
        let features: Vec<(String, bool, Vec<String>)> = policy
            .delegated
            .iter()
            .filter(|name| name.starts_with("ch-") && !policy.disabled.contains(name))
            .map(|&name| {
                if let Some(d) = policy.declared.get(name) {
                    let mut origins = d.allowlist.origins.clone();
                    if d.allowlist.self_origin && !origins.contains(&own_origin) {
                        origins.push(own_origin.clone());
                    }
                    (name.to_owned(), d.allowlist.star, origins)
                } else {
                    (name.to_owned(), false, vec![own_origin.clone()])
                }
            })
            .collect();
        return (!features.is_empty()).then(|| std::sync::Arc::new(pyro_net::HintDelegation { top_origin, features }));
    }
    if !policy.declared.keys().any(|k| k.starts_with("ch-")) {
        return None;
    }
    let top_origin = policy.origin.clone()?;
    let features: Vec<(String, bool, Vec<String>)> = policy
        .declared
        .iter()
        .filter(|(name, _)| name.starts_with("ch-") && !policy.disabled.iter().any(|d| d == &name.as_str()))
        .map(|(name, d)| (name.clone(), d.allowlist.star, d.allowlist.origins.clone()))
        .collect();
    Some(std::sync::Arc::new(pyro_net::HintDelegation { top_origin, features }))
}

/// [`feature_allowed`] for a use of `feature` by script of the realm `s` of `page`: also queues
/// the `permissions-policy-violation` report when the use is refused (`disposition: "enforce"`),
/// or would be by the report-only policy (`"report"`).
pub fn check_feature(s: &Scope<'_>, page: &Rc<PageDom>, feature: &str) -> bool {
    let verdict = page.permissions_policy.borrow().verdict(feature);
    if let Some((disposition, report_to)) = verdict.violation {
        report_violation(s, page, feature, disposition, report_to);
    }
    verdict.allowed
}

fn report_violation(s: &Scope<'_>, page: &Rc<PageDom>, feature: &str, disposition: &str, report_to: Option<String>) {
    let url = crate::csp_report::strip_url_for_report(&page.document_url());
    // The calling script's location, from the innermost page frame of the stack (reporting.js).
    let location = crate::reporting::caller_source_json(s, page, &url)
        .and_then(|text| serde_json::from_str::<Json>(&text).ok())
        .and_then(|v| match v {
            Json::Object(o) => Some(o),
            _ => None,
        });
    let mut body = Map::new();
    body.insert("featureId".into(), feature.into());
    body.insert("sourceFile".into(), location.as_ref().and_then(|l| l.get("sourceFile").cloned()).unwrap_or_else(|| url.clone().into()));
    body.insert("lineNumber".into(), location.as_ref().and_then(|l| l.get("lineNumber").cloned()).unwrap_or(Json::Null));
    body.insert("columnNumber".into(), location.as_ref().and_then(|l| l.get("columnNumber").cloned()).unwrap_or(Json::Null));
    body.insert("disposition".into(), disposition.into());
    queue_report(
        page,
        Some(s),
        ReportInput {
            report_type: "permissions-policy-violation",
            url,
            body,
            destination: Some(report_to.unwrap_or_else(|| "default".to_owned())),
        },
    );
}

pub enum PolicyTarget {
    Document(Rc<PageDom>, NodeId),
    Frame(Rc<PageDom>, NodeId),
}

impl PolicyTarget {
    fn snapshot(&self) -> PermissionsPolicy {
        match self {
            Self::Document(page, doc) => {
                if *doc == page.document() {
                    page.permissions_policy.borrow().clone()
                } else {
                    PermissionsPolicy::default()
                }
            }
            Self::Frame(page, node) => frame_policy_snapshot(page, *node),
        }
    }
}

fn frame_policy_snapshot(page: &PageDom, node: NodeId) -> PermissionsPolicy {
    let Ok(dom) = page.dom.try_borrow() else { return PermissionsPolicy::default() };
    let Ok(el) = dom.element(node) else { return PermissionsPolicy::default() };
    let allow = el.attr("allow").map(str::to_owned);
    let allowfullscreen = el.attr("allowfullscreen").is_some();
    let allowpaymentrequest = el.attr("allowpaymentrequest").is_some();
    let has_srcdoc = el.attr("srcdoc").is_some();
    let src = el.attr("src").map(str::to_owned);
    let sandbox = el.attr("sandbox").map(str::to_owned);
    let base_url = dom
        .document_base_url(page.document())
        .ok()
        .map(str::to_owned)
        .or_else(|| dom.document_data(page.document()).ok().map(|d| d.url.to_string()));
    drop(dom);

    let parent_policy = page.permissions_policy.borrow();
    let parent_origin = parent_policy.origin.as_deref();
    let sandboxed = sandbox
        .as_deref()
        .is_some_and(|s| !s.split_ascii_whitespace().any(|t| t.eq_ignore_ascii_case("allow-same-origin")));
    let (child_origin, declared_origin, src_in_sandbox) = if sandboxed {
        (None, None, Some(false))
    } else if has_srcdoc {
        (parent_origin.map(str::to_owned), parent_origin.map(str::to_owned), None)
    } else if let Some(src_val) = src.as_deref().filter(|s| !s.is_empty()) {
        let resolved = base_url
            .as_deref()
            .and_then(|b| url::Url::parse(b).ok())
            .and_then(|b| b.join(src_val).ok())
            .or_else(|| url::Url::parse(src_val).ok());
        match resolved {
            Some(u) if u.scheme() == "about" => (parent_origin.map(str::to_owned), parent_origin.map(str::to_owned), None),
            Some(u) if u.origin().is_tuple() => {
                let o = Some(u.origin().ascii_serialization());
                (o.clone(), o, None)
            }
            _ => (None, None, None),
        }
    } else {
        (parent_origin.map(str::to_owned), parent_origin.map(str::to_owned), None)
    };

    let mut disabled = Vec::new();
    let mut declared = HashMap::new();
    for &(name, default) in FEATURES {
        let parent_allows = parent_policy.enabled(name)
            && parent_policy
                .declared
                .get(name)
                .map_or(true, |d| d.allowlist.matches(child_origin.as_deref(), parent_origin, false));
        let container_allows = container_allows_in(
            name,
            allow.as_deref(),
            parent_origin,
            declared_origin.as_deref(),
            child_origin.as_deref(),
            src_in_sandbox,
        )
        .unwrap_or_else(|| match name {
            "fullscreen" if allowfullscreen => true,
            "payment" if allowpaymentrequest => true,
            _ => match default {
                DefaultAllowlist::Star => true,
                DefaultAllowlist::SelfOrigin => {
                    parent_origin.is_some()
                        && parent_origin == child_origin.as_deref()
                        && declared_origin.as_deref().is_none_or(|d| Some(d) == child_origin.as_deref())
                }
                DefaultAllowlist::Delegated => false,
            },
        });
        if !(parent_allows && container_allows) {
            disabled.push(name);
        } else if child_origin.is_none() {
            declared.insert(
                name.to_owned(),
                Declared {
                    allowlist: Allowlist { star: true, self_origin: false, origins: Vec::new() },
                    report_to: None,
                },
            );
        }
    }
    let unload_explicitly_disabled = explicit_unload_disabled(
        &parent_policy,
        parent_origin,
        child_origin.as_deref(),
        container_allows_in(
            "unload",
            allow.as_deref(),
            parent_origin,
            declared_origin.as_deref(),
            child_origin.as_deref(),
            src_in_sandbox,
        ),
    );
    PermissionsPolicy {
        origin: child_origin,
        top_origin: parent_policy.top_origin.clone(),
        disabled,
        delegated: Vec::new(),
        declared,
        report_only: HashMap::new(),
        unload_explicitly_disabled,
    }
}

/// Whether `unload` event dispatch on navigation is permitted by explicit Permissions-Policy
/// headers or container `allow` attributes (ignoring the implicit `Delegated` frame default so
/// frames without a policy still run `unload` unless explicitly disabled).
pub fn unload_allowed(page: &PageDom) -> bool {
    let policy = page.permissions_policy.borrow();
    if policy.unload_explicitly_disabled {
        return false;
    }
    policy
        .declared
        .get("unload")
        .map_or(true, |d| d.allowlist.matches(policy.origin.as_deref(), policy.origin.as_deref(), true))
}

pub struct PermissionsPolicyApi;
impl JsClass for PermissionsPolicyApi {
    const NAME: &'static str = "PermissionsPolicy";
    type Data = PolicyTarget;
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.pure_method("allowsFeature", 1, |s, data, a| {
            a.require(1, "PermissionsPolicy.allowsFeature")?;
            let feat = dom_string(a.get(0))?;
            let origin = if a.get(1).is_undefined() { None } else { Some(dom_string(a.get(1))?) };
            let policy = data.snapshot();
            Ok(s.boolean(policy.allows_feature_js(&feat, origin.as_deref())))
        });
        def.pure_method("features", 0, |s, _data, _a| {
            let items: Vec<Value<'_>> = FEATURES.iter().map(|&(name, _)| s.string(name)).collect();
            Ok(s.array(&items)?.value())
        });
        def.pure_method("allowedFeatures", 0, |s, data, _a| {
            let policy = data.snapshot();
            let items: Vec<Value<'_>> = policy.allowed_features().into_iter().map(|name| s.string(name)).collect();
            Ok(s.array(&items)?.value())
        });
        def.pure_method("getAllowlistForFeature", 1, |s, data, a| {
            a.require(1, "PermissionsPolicy.getAllowlistForFeature")?;
            let feat = dom_string(a.get(0))?;
            let policy = data.snapshot();
            let items: Vec<Value<'_>> =
                policy.get_allowlist_for_feature(&feat).into_iter().map(|o| s.string(&o)).collect();
            Ok(s.array(&items)?.value())
        });
    }
}

pub(crate) fn document_policy<'s>(s: &Scope<'s>, this: Object<'s>, n: &NodeData) -> JsResult<Value<'s>> {
    if let Some(cached) = s.get_hidden(this, "lpPermissionsPolicy")? {
        return Ok(cached);
    }
    let wrapped = s.wrap::<PermissionsPolicyApi>(PolicyTarget::Document(n.page().clone(), n.id), None)?.value();
    s.set_hidden(this, "lpPermissionsPolicy", wrapped)?;
    Ok(wrapped)
}

pub(crate) fn install_iframe(s: &Scope<'_>, factory: Value<'_>) -> JsResult<()> {
    let factory = factory.as_object().ok_or_else(|| JsError::Type("iframePermissionsPolicy factory".into()))?;
    let getter = s.function("permissionsPolicyOf", |s, _this, args| {
        let this = args.get(0);
        let Some(n) = s.unwrap::<crate::html::HtmlIFrameElement>(this) else {
            return Err(JsError::Type("Illegal invocation".into()));
        };
        let obj = this.as_object().ok_or_else(|| JsError::Type("Illegal invocation".into()))?;
        if let Some(cached) = s.get_hidden(obj, "lpPermissionsPolicy")? {
            return Ok(cached);
        }
        let wrapped = s.wrap::<PermissionsPolicyApi>(PolicyTarget::Frame(n.page().clone(), n.id), None)?.value();
        s.set_hidden(obj, "lpPermissionsPolicy", wrapped)?;
        Ok(wrapped)
    })?;
    let hook = factory.call(None, &[getter.value()])?.as_object().ok_or_else(|| JsError::Type("iframe hook".into()))?;
    s.after_populate::<crate::html::HtmlIFrameElement>(hook)
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: Option<&str> = Some("https://a.test");
    const B: Option<&str> = Some("https://b.test");

    fn declared(value: &str, feature: &str) -> Declared {
        parse_header(value).remove(feature).unwrap()
    }

    #[test]
    fn header_members() {
        let d = declared("camera=(), fullscreen=*, geolocation=(self \"https://b.test\");report-to=ep", "geolocation");
        assert!(d.allowlist.self_origin && !d.allowlist.star);
        assert_eq!(d.allowlist.origins, vec!["https://b.test".to_owned()]);
        assert_eq!(d.report_to.as_deref(), Some("ep"));
        assert_eq!(declared("camera=()", "camera").allowlist, Allowlist::default());
        assert!(declared("fullscreen=*", "fullscreen").allowlist.star);
        assert!(declared("fullscreen=self", "fullscreen").allowlist.self_origin);
        assert!(parse_header("not a dictionary").is_empty());
    }

    #[test]
    fn allowlist_matching() {
        let list = declared("camera=(self \"https://b.test\")", "camera").allowlist;
        assert!(list.matches(A, A, true));
        assert!(list.matches(A, A, false));
        assert!(list.matches(B, A, false));
        assert!(!list.matches(Some("https://c.test"), A, false));
        assert!(!Allowlist::default().matches(A, A, true));
    }

    #[test]
    fn container_policy() {
        assert_eq!(container_allows("camera", Some("camera"), A, B, B), Some(true));
        assert_eq!(container_allows("camera", Some("camera"), A, B, A), Some(false));
        assert_eq!(container_allows("camera", Some("camera 'none'"), A, B, B), Some(false));
        assert_eq!(container_allows("camera", Some("microphone"), A, B, B), None);
        assert_eq!(container_allows_in("camera", Some("camera"), A, None, None, Some(true)), Some(true));
        assert_eq!(container_allows_in("camera", Some("camera"), A, None, None, Some(false)), Some(false));
        assert_eq!(container_allows_in("camera", Some("camera"), A, None, None, None), Some(false));
    }

    #[test]
    fn enabled_follows_inheritance_and_header() {
        let mut policy = PermissionsPolicy::top_level(A.map(str::to_owned));
        assert!(policy.enabled("camera"));
        assert!(policy.enabled("not-a-feature"));
        policy.declared = parse_header("camera=()");
        assert!(!policy.enabled("camera"));
        assert!(policy.enabled("microphone"));
        policy.disabled.push("microphone");
        assert!(!policy.enabled("microphone"));
        assert!(feature("fullscreen").is_some());
    }

    #[test]
    fn js_api_wildcard_and_allowlist() {
        let mut policy = PermissionsPolicy::top_level(A.map(str::to_owned));
        policy.declared = parse_header(
            "fullscreen=(\"https://*.a.test\" \"https://*.*.a.test\" \"*://a.test\" \"https://example.*.a.test\" \"https://b.test\"), camera=()",
        );
        assert_eq!(
            policy.get_allowlist_for_feature("fullscreen"),
            vec!["https://*.a.test".to_owned(), "https://b.test".to_owned()]
        );
        assert!(!policy.allows_feature_js("fullscreen", None));
        assert!(policy.allows_feature_js("fullscreen", Some("https://sub.a.test")));
        assert!(!policy.allows_feature_js("fullscreen", Some("https://a.test")));
        assert!(!policy.allows_feature_js("unknown-feature", None));
        assert_eq!(policy.get_allowlist_for_feature("camera"), Vec::<String>::new());
        policy.declared = parse_header("fullscreen=(\"https:\"), camera=(\"https://*:8443\"), microphone=(\"https://a.test:*\")");
        assert_eq!(policy.get_allowlist_for_feature("fullscreen"), vec!["https:".to_owned()]);
        assert_eq!(policy.get_allowlist_for_feature("camera"), vec!["https://*:8443".to_owned()]);
        assert_eq!(policy.get_allowlist_for_feature("microphone"), vec!["https://a.test:*".to_owned()]);
        assert!(policy.allows_feature_js("fullscreen", Some("https://other.test:9000")));
        assert!(!policy.allows_feature_js("fullscreen", Some("http://other.test")));
        assert!(policy.allows_feature_js("camera", Some("https://other.test:8443")));
        assert!(!policy.allows_feature_js("camera", Some("https://other.test:9000")));
        assert!(policy.allows_feature_js("microphone", Some("https://a.test:9000")));
    }

    #[test]
    fn shared_worker_allow_option_and_connect_matching() {
        let mut parent = PermissionsPolicy::top_level(A.map(str::to_owned));
        parent.declared = parse_header("serial=(), hid=(self)");
        let same_origin = url::Url::parse("blob:https://a.test/1").unwrap();
        let data_url = url::Url::parse("data:text/javascript,").unwrap();

        assert!(shared_worker_policy_from(&parent, &same_origin, Some("serial")).is_err());
        assert!(shared_worker_policy_from(&parent, &data_url, Some("hid")).is_err());
        assert!(shared_worker_policy_from(&parent, &same_origin, Some("hid")).is_ok());
        assert!(shared_worker_policy_from(&parent, &data_url, Some("usb")).is_ok());

        let open = PermissionsPolicy::top_level(A.map(str::to_owned));
        let p_ab = shared_worker_policy_from(&open, &same_origin, Some("serial; usb")).unwrap();
        let p_ba = shared_worker_policy_from(&open, &same_origin, Some("usb; serial")).unwrap();
        let p_a = shared_worker_policy_from(&open, &same_origin, Some("serial")).unwrap();
        let p_geo = shared_worker_policy_from(&open, &same_origin, Some("geolocation")).unwrap();
        assert_eq!(p_ab.disabled_features(), p_ba.disabled_features());
        assert_ne!(p_ab.disabled_features(), p_a.disabled_features());
        assert_ne!(p_ab.disabled_features(), p_geo.disabled_features());
    }
}
