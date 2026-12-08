//! Document Policy parsing, required-policy inheritance, enforcement, and `document-policy-violation` reporting.

use std::rc::Rc;

use pyro_js::Scope;
use serde_json::{Map, Value as Json};

use crate::page::PageDom;
use crate::reporting_store::{queue_report, ReportInput};

#[derive(Clone, Debug, PartialEq)]
enum PolicyValue {
    Bool(bool),
    Float(f64),
    Token(String),
}

#[derive(Clone, Debug, PartialEq)]
struct Directive {
    feature: String,
    raw: String,
    value: PolicyValue,
    report_to: Option<String>,
}

/// Active Document Policy state for a document (`Document-Policy` and `Document-Policy-Report-Only`).
#[derive(Clone, Debug, Default)]
pub(crate) struct DocumentPolicyState {
    enforced: Vec<Directive>,
    report_only: Vec<Directive>,
}

impl DocumentPolicyState {
    pub(crate) fn set(&mut self, enforced: Option<&str>, report_only: Option<&str>) {
        self.enforced = enforced.and_then(parse_directives).unwrap_or_default();
        self.report_only = report_only.and_then(parse_directives).unwrap_or_default();
    }

    fn bool_feature(&self, report_only: bool, feature: &str) -> Option<(bool, Option<String>)> {
        let list = if report_only { &self.report_only } else { &self.enforced };
        list.iter()
            .rev()
            .find(|d| d.feature == feature)
            .and_then(|d| match d.value {
                PolicyValue::Bool(v) => Some((v, d.report_to.clone())),
                _ => None,
            })
    }
}

fn split_dictionary_members(text: &str) -> Option<Vec<&str>> {
    let mut parts = Vec::new();
    let (mut start, mut quoted, mut escaped) = (0, false, false);
    for (i, c) in text.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            ',' if !quoted => {
                parts.push(&text[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    if quoted {
        return None;
    }
    parts.push(&text[start..]);
    if text.trim().is_empty() {
        return Some(Vec::new());
    }
    Some(parts)
}

fn parse_report_to_param(params: &str) -> Option<String> {
    for raw in params.split(';') {
        let raw = raw.trim();
        let Some((k, v)) = raw.split_once('=') else { continue };
        if k.trim().eq_ignore_ascii_case("report-to") {
            let v = v.trim().trim_matches('"');
            if !v.is_empty() {
                return Some(v.to_owned());
            }
        }
    }
    None
}

fn valid_feature_key(key: &str) -> bool {
    let mut chars = key.chars();
    let first_ok = chars.next().is_some_and(|c| c.is_ascii_lowercase() || c == '*');
    first_ok && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '-' | '.' | '*'))
}

fn parse_directives(header: &str) -> Option<Vec<Directive>> {
    let parts = split_dictionary_members(header)?;
    let mut out: Vec<Directive> = Vec::new();
    for part in parts {
        let part = part.trim_matches(|c| c == ' ' || c == '\t');
        if part.is_empty() {
            continue;
        }
        let mut semi_idx = part.len();
        let mut in_string = false;
        let mut skip = false;
        for (i, c) in part.char_indices() {
            match c {
                _ if skip => skip = false,
                '\\' if in_string => skip = true,
                '"' => in_string = !in_string,
                ';' if !in_string => {
                    semi_idx = i;
                    break;
                }
                _ => {}
            }
        }
        let member = part[..semi_idx].trim_end_matches(|c| c == ' ' || c == '\t');
        let report_to = (semi_idx < part.len()).then(|| parse_report_to_param(&part[semi_idx + 1..])).flatten();
        let (key, rhs) = match member.split_once('=') {
            Some((k, v)) => (k.trim(), Some(v.trim())),
            None => (member, None),
        };
        if !valid_feature_key(key) {
            return None;
        }
        let (feature, value) = match (key, rhs) {
            (k, None) if k.starts_with("no-") && k.len() > 3 => (k[3..].to_owned(), PolicyValue::Bool(false)),
            (k, None) => (k.to_owned(), PolicyValue::Bool(true)),
            (k, Some("?0")) => (k.to_owned(), PolicyValue::Bool(false)),
            (k, Some("?1")) => (k.to_owned(), PolicyValue::Bool(true)),
            (k, Some(v)) => {
                if let Ok(num) = v.parse::<f64>() {
                    if num.is_finite() {
                        (k.to_owned(), PolicyValue::Float(num))
                    } else {
                        (k.to_owned(), PolicyValue::Token(v.to_owned()))
                    }
                } else {
                    (k.to_owned(), PolicyValue::Token(v.to_owned()))
                }
            }
        };
        let entry = Directive { feature, raw: member.to_owned(), value, report_to };
        if let Some(pos) = out.iter().position(|d| d.feature == entry.feature) {
            out.remove(pos);
        }
        out.push(entry);
    }
    Some(out)
}

fn stricter<'a>(child: &'a Directive, parent: &'a Directive) -> &'a Directive {
    match (&child.value, &parent.value) {
        (PolicyValue::Bool(c), PolicyValue::Bool(p)) if *c && !*p => parent,
        (PolicyValue::Float(c), PolicyValue::Float(p)) if *p < *c => parent,
        _ => child,
    }
}

/// Computes the combined `Sec-Required-Document-Policy` / effective required policy from a frame's
/// `policy` (or `Require-Document-Policy`) and its parent's required policy, keeping the stricter
/// directive whenever both constrain the same feature.
pub fn merge_required_policy(child: Option<&str>, parent: Option<&str>) -> Option<String> {
    let child_dirs = child.and_then(parse_directives).unwrap_or_default();
    let parent_dirs = parent.and_then(parse_directives).unwrap_or_default();
    let mut merged: Vec<String> = Vec::new();
    let mut covered: Vec<&str> = Vec::new();
    for c in &child_dirs {
        let chosen = match parent_dirs.iter().find(|p| p.feature == c.feature) {
            Some(p) => stricter(c, p),
            None => c,
        };
        merged.push(chosen.raw.clone());
        covered.push(&c.feature);
    }
    for p in &parent_dirs {
        if !covered.iter().any(|&f| f == p.feature) {
            merged.push(p.raw.clone());
        }
    }
    (!merged.is_empty()).then(|| merged.join(", "))
}

fn report_violation(
    s: Option<&Scope<'_>>,
    page: &Rc<PageDom>,
    feature: &str,
    disposition: &str,
    source_override: Option<&str>,
    report_to: Option<String>,
) {
    let url = crate::csp_report::strip_url_for_report(&page.document_url());
    let location = if source_override.is_none() {
        s.and_then(|s| {
            crate::reporting::MODULE
                .helper(s, page, "callerSource", &[])
                .ok()
                .and_then(|v| v.as_string())
                .and_then(|text| serde_json::from_str::<Json>(&text).ok())
                .and_then(|v| match v {
                    Json::Object(o) => Some(o),
                    _ => None,
                })
        })
    } else {
        None
    };
    let mut body = Map::new();
    body.insert("featureId".into(), feature.into());
    let source_file = source_override
        .map(|src| Json::String(crate::csp_report::strip_url_for_report(src)))
        .unwrap_or_else(|| {
            location
                .as_ref()
                .and_then(|l| l.get("sourceFile").cloned())
                .unwrap_or_else(|| url.clone().into())
        });
    body.insert("sourceFile".into(), source_file);
    body.insert(
        "lineNumber".into(),
        location.as_ref().and_then(|l| l.get("lineNumber").cloned()).unwrap_or(Json::Null),
    );
    body.insert(
        "columnNumber".into(),
        location.as_ref().and_then(|l| l.get("columnNumber").cloned()).unwrap_or(Json::Null),
    );
    body.insert("disposition".into(), disposition.into());
    queue_report(
        page,
        s,
        ReportInput {
            report_type: "document-policy-violation",
            url,
            body,
            destination: Some(report_to.unwrap_or_else(|| "default".to_owned())),
        },
    );
}

/// Checks Document Policy (`sync-xhr=?0`) for synchronous XHR, emitting `document-policy-violation`
/// reports for enforced and/or report-only policies. Returns `false` if enforced disallowance blocks.
pub(crate) fn check_sync_xhr(s: &Scope<'_>, page: &Rc<PageDom>) -> bool {
    let (enforced_disallows, ro_disallows) = {
        let st = page.document_policy.borrow();
        let enforced = st.bool_feature(false, "sync-xhr").filter(|(v, _)| !*v).map(|(_, rt)| rt);
        let ro = st.bool_feature(true, "sync-xhr").filter(|(v, _)| !*v).map(|(_, rt)| rt);
        (enforced, ro)
    };
    if let Some(rt) = ro_disallows {
        report_violation(Some(s), page, "sync-xhr", "report", None, rt);
    }
    if let Some(rt) = enforced_disallows {
        report_violation(Some(s), page, "sync-xhr", "enforce", None, rt);
        return false;
    }
    true
}

/// Checks `network-efficiency-guardrails` Document Policy for finished subresource fetches.
pub(crate) fn check_guardrails_resource(
    page: &Rc<PageDom>,
    url: &str,
    status: u16,
    content_type: &str,
    content_encoding: &str,
) {
    if !(200..300).contains(&status) || !content_encoding.is_empty() {
        return;
    }
    if !(content_type == "text/css" || content_type == "application/json" || content_type.ends_with("+json")) {
        return;
    }
    let (enforced_on, ro_on) = {
        let st = page.document_policy.borrow();
        let enforced = st.bool_feature(false, "network-efficiency-guardrails").filter(|(v, _)| *v).map(|(_, rt)| rt);
        let ro = st.bool_feature(true, "network-efficiency-guardrails").filter(|(v, _)| *v).map(|(_, rt)| rt);
        (enforced, ro)
    };
    if let Some(rt) = ro_on {
        report_violation(None, page, "network-efficiency-guardrails", "report", Some(url), rt);
    }
    if let Some(enforced_on) = enforced_on {
        report_violation(None, page, "network-efficiency-guardrails", "enforce", Some(url), enforced_on);
    }
}

/// Whether the `Document-Policy` response headers allow `js-profiling`.
pub fn js_profiling_policy(headers: &pyro_net::http::HeaderMap) -> bool {
    let mut text = String::new();
    for value in headers.get_all("document-policy").iter() {
        let Ok(value) = value.to_str() else { return false };
        if !text.is_empty() {
            text.push_str(", ");
        }
        text.push_str(value);
    }
    let Some(directives) = parse_directives(&text) else { return false };
    let mut allowed = false;
    for d in directives {
        match (d.feature.as_str(), &d.value) {
            ("js-profiling", PolicyValue::Bool(v)) => allowed = *v,
            ("no-js-profiling", PolicyValue::Bool(true)) => allowed = false,
            ("js-profiling-mode", PolicyValue::Token(t)) if matches!(t.as_str(), "eager" | "lazy") => allowed = true,
            ("js-profiling" | "no-js-profiling" | "js-profiling-mode", _) => return false,
            _ => {}
        }
    }
    allowed
}

#[cfg(test)]
mod tests {
    use super::merge_required_policy;

    #[test]
    fn merges_required_policies_and_picks_stricter() {
        assert_eq!(merge_required_policy(None, Some("sync-xhr=?0")).as_deref(), Some("sync-xhr=?0"));
        assert_eq!(
            merge_required_policy(Some("force-load-at-top=?0"), Some("sync-xhr=?0")).as_deref(),
            Some("force-load-at-top=?0, sync-xhr=?0")
        );
        assert_eq!(
            merge_required_policy(Some("lossless-images-max-bpp=4"), Some("lossless-images-max-bpp=1.0")).as_deref(),
            Some("lossless-images-max-bpp=1.0")
        );
        assert_eq!(
            merge_required_policy(Some("lossless-images-max-bpp=0.9"), Some("lossless-images-max-bpp=1.0")).as_deref(),
            Some("lossless-images-max-bpp=0.9")
        );
        assert_eq!(
            merge_required_policy(Some("no-font-display-late-swap"), Some("lossless-images-max-bpp=1.0")).as_deref(),
            Some("no-font-display-late-swap, lossless-images-max-bpp=1.0")
        );
    }
}
