//! Context cookie commands. Native validity and retention limits belong to
//! pyro-net; CDP owns parameter normalization and wire representation.

use pyro_net::cookies::{Access, Cookie, CookieJar, SameSite, SiteContext, MAX_TOTAL};
use pyro_net::Url;
use serde::Deserialize;
use serde_json::{json, Value};

use super::EngineHost;
use crate::msg::{CdpError, CdpResult, Command};
use crate::target::{ContextKey, PageCommand};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CookieParam {
    name: String,
    value: String,
    url: Option<String>,
    domain: Option<String>,
    path: Option<String>,
    expires: Option<f64>,
    #[serde(default)]
    secure: bool,
    #[serde(default)]
    http_only: bool,
    same_site: Option<String>,
    priority: Option<String>,
    source_scheme: Option<String>,
    source_port: Option<i32>,
    partition_key: Option<Value>,
    #[serde(default)]
    same_party: bool,
}

struct NormalizedCookie {
    name: String,
    value: String,
    domain: String,
    path: String,
    expires: Option<f64>,
    secure: bool,
    http_only: bool,
    same_site: SameSite,
    partition_key: Option<String>,
    partition_has_cross_site_ancestor: bool,
}

fn invalid_cookie() -> CdpError {
    CdpError::invalid_params("Invalid cookie fields")
}

/// Parses a CDP `partitionKey` (a `CookiePartitionKey` object `{ topLevelSite,
/// hasCrossSiteAncestor? }` or a legacy `topLevelSite` string) into `(site,
/// has_cross_site_ancestor)` normalized with `pyro_net::cookies::partition_key`.
fn parse_partition_key(value: Option<Value>) -> CdpResult<Option<(String, bool)>> {
    let normalize_site = |raw: &str| -> CdpResult<String> {
        let url = Url::parse(raw).map_err(|_| invalid_cookie())?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(invalid_cookie());
        }
        pyro_net::cookies::partition_key(&url).ok_or_else(invalid_cookie)
    };
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some((normalize_site(&s)?, false))),
        Some(Value::Object(map)) => {
            let site = map.get("topLevelSite").and_then(Value::as_str).ok_or_else(invalid_cookie)?;
            let cross = match map.get("hasCrossSiteAncestor") {
                None | Some(Value::Null) => false,
                Some(Value::Bool(b)) => *b,
                Some(_) => return Err(invalid_cookie()),
            };
            Ok(Some((normalize_site(site)?, cross)))
        }
        Some(_) => Err(invalid_cookie()),
    }
}

impl CookieParam {
    fn normalize(self) -> CdpResult<NormalizedCookie> {
        if self.same_party {
            return Err(CdpError::server("Setting SameParty cookies through CDP is not supported"));
        }
        let partition = parse_partition_key(self.partition_key)?;
        if self.priority.as_deref().is_some_and(|p| p != "Medium")
            || self.source_scheme.as_deref().is_some_and(|s| s != "Unset")
            || self.source_port.is_some_and(|p| p != -1)
        {
            return Err(CdpError::server("Cookie priority and source overrides are not supported"));
        }
        let url =
            self.url.filter(|s| !s.is_empty()).map(|s| Url::parse(&s).map_err(|_| invalid_cookie())).transpose()?;
        if url.as_ref().is_some_and(|u| !matches!(u.scheme(), "http" | "https") || u.host_str().is_none()) {
            return Err(invalid_cookie());
        }
        // As upstream/CDP, explicit domain overrides URL host; only a leading
        // dot requests a domain cookie. An HTTPS URL always implies Secure.
        let domain = self
            .domain
            .filter(|s| !s.is_empty())
            .or_else(|| url.as_ref().and_then(|u| u.host_str().map(str::to_owned)))
            .ok_or_else(invalid_cookie)?;
        let same_site = match self.same_site.as_deref() {
            None => SameSite::Unspecified,
            Some("Strict") => SameSite::Strict,
            Some("Lax") => SameSite::Lax,
            Some("None") => SameSite::None,
            _ => return Err(invalid_cookie()),
        };
        Ok(NormalizedCookie {
            name: self.name,
            value: self.value,
            domain,
            path: self.path.unwrap_or_else(|| "/".into()),
            expires: self.expires.filter(|v| *v >= 0.0),
            secure: self.secure || url.as_ref().is_some_and(|u| u.scheme() == "https"),
            http_only: self.http_only,
            same_site,
            partition_key: partition.as_ref().map(|(site, _)| site.clone()),
            partition_has_cross_site_ancestor: partition.as_ref().is_some_and(|(_, cross)| *cross),
        })
    }
}

impl NormalizedCookie {
    fn apply(&self, jar: &mut CookieJar) -> bool {
        jar.set_cookie_with_partition(
            &self.name,
            &self.value,
            &self.domain,
            &self.path,
            self.expires,
            self.secure,
            self.http_only,
            self.same_site,
            self.partition_key.clone(),
            self.partition_has_cross_site_ancestor,
        )
    }
}

impl EngineHost {
    pub(super) fn set_cookies_json(&self, context: ContextKey, cookies: &[Value]) -> CdpResult<()> {
        let context = self.contexts.get(&context).ok_or_else(|| CdpError::server("Browser context is gone"))?;
        let net =
            self.thread.browser.context_net(context.id).ok_or_else(|| CdpError::server("Browser context is gone"))?;
        let parsed: Vec<CookieParam> = serde_json::from_value(Value::Array(cookies.to_vec()))
            .map_err(|e| CdpError::invalid_params(format!("invalid cookie: {e}")))?;
        set_cookies(net, parsed)
    }

    pub(super) fn storage_command(&self, command: &Command<'_>, context: Option<ContextKey>) -> CdpResult<Value> {
        let context = context
            .and_then(|key| self.contexts.get(&key))
            .ok_or_else(|| CdpError::server("Browser context is gone"))?;
        let net =
            self.thread.browser.context_net(context.id).ok_or_else(|| CdpError::server("Browser context is gone"))?;
        match command.method.as_ref() {
            "Storage.getCookies" => {
                let cookies: Vec<_> = net.cookies().lock().unwrap().all().iter().map(cookie_wire).collect();
                Ok(json!({"cookies":cookies}))
            }
            "Storage.clearCookies" => {
                net.cookies().lock().unwrap().clear();
                Ok(json!({}))
            }
            // Chrome's `Storage.runBounceTrackingMitigations`: the bounce tracking timer's run with no grace
            // period (what WebDriver's `run_bounce_tracking_mitigations` calls); the sites it deleted.
            "Storage.runBounceTrackingMitigations" => {
                let sites = self
                    .thread
                    .browser
                    .run_bounce_tracking_mitigations(context.id, std::time::Duration::ZERO)
                    .ok_or_else(|| CdpError::server("Browser context is gone"))?;
                Ok(json!({"deletedSites":sites}))
            }
            "Storage.setCookies" => {
                #[derive(Deserialize)]
                struct Params {
                    cookies: Vec<CookieParam>,
                }
                let params: Params = command.params()?;
                set_cookies(net, params.cookies)?;
                Ok(json!({}))
            }
            _ => Err(CdpError::unsupported(&command.method)),
        }
    }

    /// Network-domain cookie commands on a page session: the page's
    /// browser context's jar.
    pub(super) fn network_cookies(&mut self, action: &str, cmd: &PageCommand<'_, '_>) -> CdpResult<Option<Value>> {
        let state = self.pages.get(&cmd.page).ok_or_else(|| CdpError::server("page is gone"))?;
        let page = state.id;
        let context = self.contexts.get(&state.context).ok_or_else(|| CdpError::server("Browser context is gone"))?;
        let net =
            self.thread.browser.context_net(context.id).ok_or_else(|| CdpError::server("Browser context is gone"))?;
        match action {
            "getCookies" => {
                #[derive(Deserialize)]
                struct Params {
                    urls: Option<Vec<String>>,
                }
                let requested = cmd.command.params::<Params>()?.urls;
                let browser = &self.thread.browser;
                let partition = browser.page(page).and_then(|p| p.main_frame.page_dom.as_ref()?.cookie_partition_key());
                // A URL can be loaded by both a first-party frame and a
                // same-site descendant of a cross-site frame. Keep those
                // partition keys distinct even when the URL strings match.
                let frames: Vec<_> = browser.frames(page).into_iter().filter_map(|frame| {
                    let url = Url::parse(&frame.url).ok()?;
                    let cross = browser.frame(page, &frame.id)?.page_dom.as_ref()?.cookie_site_context()
                        == SiteContext::CrossSite;
                    Some((url, cross))
                }).collect();
                let urls = match requested {
                    None => frames,
                    Some(list) => {
                        let mut queries = Vec::new();
                        for url in list.iter().filter_map(|value| Url::parse(value).ok()) {
                            let mut matched = false;
                            for (_, cross) in frames.iter().filter(|(frame_url, _)| frame_url == &url) {
                                queries.push((url.clone(), *cross));
                                matched = true;
                            }
                            if !matched {
                                let cross = pyro_net::cookies::partition_key(&url) != partition;
                                queries.push((url, cross));
                            }
                        }
                        queries
                    }
                };
                let mut jar = net.cookies().lock().unwrap();
                let now = pyro_net::cookies::now_secs();
                let mut cookies: Vec<Value> = Vec::new();
                let mut seen = std::collections::HashSet::new();
                for (url, cross) in urls {
                    for c in jar.matching_partition(&url, Access::Http, SiteContext::SameSite, now, partition.as_deref(), cross) {
                        if seen.insert((c.name.clone(), c.domain.clone(), c.path.clone(), c.host_only,
                                        c.partition_key.clone(), c.partition_has_cross_site_ancestor)) {
                            cookies.push(cookie_wire(c));
                        }
                    }
                }
                Ok(Some(json!({ "cookies": cookies })))
            }
            "setCookie" => {
                let cookie = cmd.command.params::<CookieParam>()?.normalize()?;
                let success = cookie.apply(&mut net.cookies().lock().unwrap());
                Ok(Some(json!({ "success": success })))
            }
            "setCookies" => {
                #[derive(Deserialize)]
                struct Params {
                    cookies: Vec<CookieParam>,
                }
                set_cookies(net, cmd.command.params::<Params>()?.cookies)?;
                Ok(Some(json!({})))
            }
            "deleteCookies" => {
                #[derive(Deserialize)]
                struct Params {
                    name: String,
                    url: Option<String>,
                    domain: Option<String>,
                    path: Option<String>,
                    #[serde(rename = "partitionKey")]
                    partition_key: Option<Value>,
                }
                let p: Params = cmd.command.params()?;
                let partition = parse_partition_key(p.partition_key)?;
                let url_host =
                    p.url.as_deref().and_then(|u| Url::parse(u).ok()).and_then(|u| u.host_str().map(str::to_owned));
                let domain = p.domain.or(url_host);
                if p.url.is_none() && domain.is_none() {
                    return Err(CdpError::invalid_params("At least one of the url and domain needs to be specified"));
                }
                net.cookies().lock().unwrap().delete_in_partition(
                    &p.name,
                    domain.as_deref(),
                    p.path.as_deref(),
                    partition.as_ref().map(|(k, _)| k.as_str()),
                    partition.as_ref().is_some_and(|(_, cross)| *cross),
                );
                Ok(Some(json!({})))
            }
            "clearBrowserCookies" => {
                net.cookies().lock().unwrap().clear();
                Ok(Some(json!({})))
            }
            _ => Err(CdpError::unsupported(&cmd.command.method)),
        }
    }
}

/// `Network.Cookie` of `c`.
fn cookie_wire(c: &Cookie) -> Value {
    let mut wire = json!({
        "name":c.name, "value":c.value,
        "domain":if c.host_only { c.domain.clone() } else { format!(".{}", c.domain) },
        "path":c.path, "expires":c.expires.unwrap_or(-1.0), "size":c.size(),
        "httpOnly":c.http_only, "secure":c.secure, "session":c.expires.is_none(), "priority":"Medium",
    });
    if let Some(site) = &c.partition_key {
        wire["partitionKey"] = json!({
            "topLevelSite": site,
            "hasCrossSiteAncestor": c.partition_has_cross_site_ancestor,
        });
    }
    if c.same_site != SameSite::Unspecified {
        wire["sameSite"] = json!(match c.same_site {
            SameSite::Strict => "Strict",
            SameSite::Lax => "Lax",
            SameSite::None => "None",
            SameSite::Unspecified => unreachable!(),
        });
    }
    wire
}

/// Sets `cookies` in `net`'s jar, all or none: every entry is validated
/// with the native rules before the real jar changes.
fn set_cookies(net: &pyro_net::NetClient, cookies: Vec<CookieParam>) -> CdpResult<()> {
    if cookies.len() > MAX_TOTAL {
        return Err(CdpError::invalid_params("Too many cookies in one batch"));
    }
    let cookies: Vec<_> = cookies.into_iter().map(CookieParam::normalize).collect::<CdpResult<_>>()?;
    let mut validation = CookieJar::new();
    for cookie in &cookies {
        if !cookie.apply(&mut validation) {
            return Err(invalid_cookie());
        }
    }
    let mut jar = net.cookies().lock().unwrap();
    for cookie in cookies {
        if !cookie.apply(&mut jar) {
            return Err(invalid_cookie());
        }
    }
    Ok(())
}
