//! Device Bound Session Credentials on the I/O thread (<https://w3c.github.io/webappsec-dbsc/>):
//! the requests a registration and a refresh make, the hold a missing bound cookie puts on a
//! request, and where a response's `Secure-Session-*` headers and `Clear-Site-Data` act. The
//! session store, parsers and proofs are `crate::dbsc`.
//!
//! The registration and refresh requests are made in the context of the request that caused them
//! (its initiator, partition and credentials decide which cookies go out and which `Set-Cookie`
//! are kept, as Chrome does it: a third-party frame's registration is a third-party request). They
//! are plain POSTs outside the fetch machinery: no redirects, no cache, no CDP events.

use super::*;
use crate::dbsc;

/// How many sessions one request waits for: each refreshes at most once per request.
const MAX_REFRESHES: usize = 8;
/// The most a registration, refresh or `.well-known` answer may weigh.
const MAX_BODY: usize = 1 << 20;
/// How long one of those requests may take.
const TIMEOUT: Duration = Duration::from_secs(20);
/// How long a request is held for the refreshes it needs, in all (the spec lets a user agent give up on a
/// deferred request: it then goes out with the cookies it has).
const DEFER_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a response is held for the registrations it asks for, in all.
const REGISTER_TIMEOUT: Duration = Duration::from_secs(15);
/// Ends a refresh in the store when it goes out of scope, whichever way.
struct RefreshGuard<'a> {
    io: &'a Io,
    site: String,
    id: String,
    outcome: dbsc::Outcome,
}

impl Drop for RefreshGuard<'_> {
    fn drop(&mut self) {
        self.io.dbsc_state().refreshed(&self.site, &self.id, self.outcome);
    }
}

/// RSA key generation is seconds of CPU: one at a time in the process, whatever the server asks for.
static KEYGEN: std::sync::OnceLock<Arc<tokio::sync::Semaphore>> = std::sync::OnceLock::new();

struct Answer {
    status: StatusCode,
    headers: HeaderMap,
    body: Bytes,
    /// The SameSite context the answer's cookies were stored in.
    ctx: SiteContext,
}

fn lists_origin(value: Option<&serde_json::Value>, origin: &str) -> bool {
    value.and_then(|v| v.as_array()).is_some_and(|list| list.iter().any(|o| o.as_str() == Some(origin)))
}

impl Io {
    fn dbsc_state(&self) -> std::sync::MutexGuard<'_, dbsc::State> {
        self.shared.dbsc.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn dbsc_sync(&self, state: &dbsc::State) {
        self.shared.dbsc_active.store(!state.sessions.is_empty(), Ordering::Relaxed);
    }

    /// §8.5: refreshes the sessions this request is waiting for, one request each, before its
    /// cookies are chosen. Returns whether any refresh ran and any `Secure-Session-Skipped` header value.
    pub(super) async fn dbsc_refresh_hop(&self, req: &Request, origin_url: Option<&Url>, site: FetchSite) -> (bool, Option<String>) {
        // A server that does not answer holds the request for `DEFER_TIMEOUT` once; its session is then
        // left alone for a while (`State::refreshed`), so it cannot stall every later request.
        match tokio::time::timeout(DEFER_TIMEOUT, self.dbsc_refresh_sessions(req, origin_url, site)).await {
            Ok(outcome) => outcome,
            Err(_) => (true, None),
        }
    }

    async fn dbsc_refresh_sessions(&self, req: &Request, origin_url: Option<&Url>, site: FetchSite) -> (bool, Option<String>) {
        let (ctx, ancestor) = cookie_site_context(req, origin_url, site, false);
        let partition = request_cookie_partition(req, &req.url).map(Cow::into_owned);
        // Who started the request: its own origin, or for a navigation the document that started it; the
        // browser only for a top-level navigation nobody started, never for a frame's load.
        let initiator_url = req.initiator_origin.as_deref().and_then(|o| Url::parse(o).ok());
        // A navigation's own `origin` is not who started it (a POST navigation carries the navigated frame's
        // document there): only `initiator_origin` says that.
        let navigation = matches!(req.destination, Destination::Document | Destination::Iframe);
        let initiator = dbsc::initiator_of(
            req.origin.as_deref().filter(|_| !navigation),
            origin_url.filter(|_| !navigation),
            req.initiator_origin.as_deref(),
            initiator_url.as_ref(),
            // Only a top-level navigation nobody started is the browser's: a frame's load, or any other request
            // that names no origin, is an opaque initiator (fail closed).
            req.destination != Destination::Document,
        );
        let mut skipped: Vec<String> = {
            let state = self.dbsc_state();
            let mut jar = self.cookies.lock().unwrap_or_else(|e| e.into_inner());
            state.skipped_in_backoff(&req.url, &initiator, &mut jar, ctx, ancestor, partition.as_deref())
        };
        let mut deferred: Vec<(String, String)> = Vec::new();
        let mut waited = false;
        while deferred.len() < MAX_REFRESHES {
            let pick = {
                let mut state = self.dbsc_state();
                let mut jar = self.cookies.lock().unwrap_or_else(|e| e.into_inner());
                let found = state.due(&req.url, &initiator, &mut jar, ctx, ancestor, partition.as_deref(), &deferred);
                found
            };
            match pick {
                None => break,
                Some(dbsc::Pick::Wait) => {
                    waited = true;
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    // The refresh another request runs may restore the cookie: the next look finds out.
                }
                Some(dbsc::Pick::Refresh(due)) => {
                    let due_id = due.id.clone();
                    deferred.push((due.site.clone(), due_id.clone()));
                    // Marks the refresh as failed if this future is dropped (the deadline, a cancelled request).
                    let mut guard = RefreshGuard {
                        io: self,
                        site: due.site.clone(),
                        id: due_id.clone(),
                        outcome: dbsc::Outcome::Failed,
                    };
                    match self.dbsc_refresh(req, origin_url, due).await {
                        dbsc::Outcome::Ok => {
                            // The server said yes: the cookie it was asked for must be there now, or this
                            // session is not helping and backs off like a failing one.
                            let missing = {
                                let state = self.dbsc_state();
                                let mut jar = self.cookies.lock().unwrap_or_else(|e| e.into_inner());
                                state.still_missing(&guard.site, &guard.id, &req.url, &mut jar, ctx, ancestor, partition.as_deref())
                            };
                            guard.outcome = if missing { dbsc::Outcome::NoCookie } else { dbsc::Outcome::Ok };
                        }
                        outcome => guard.outcome = outcome,
                    }
                    if guard.outcome != dbsc::Outcome::Ok && !skipped.contains(&due_id) {
                        skipped.push(due_id);
                    }
                }
            }
        }
        let debug_header = (!skipped.is_empty()).then(|| {
            skipped
                .into_iter()
                .map(|id| format!("server_error;session_identifier=\"{id}\""))
                .collect::<Vec<_>>()
                .join(", ")
        });
        (waited || !deferred.is_empty(), debug_header)
    }

    /// A WebSocket handshake is a request in scope of a session like any other.
    pub(super) async fn dbsc_refresh_websocket(&self, req: &websocket::WebSocketRequest, http_url: &Url) {
        if req.defaults.ephemeral_cookies.is_some() {
            return;
        }
        let mut r = Request::get(http_url.clone(), Destination::WebSocket);
        r.mode = RequestMode::Cors;
        r.credentials = Credentials::Include;
        r.origin = Some(req.origin.clone());
        r.top_level_site = req.top_level_site.clone();
        r.cross_site_ancestor = req.cross_site_ancestor;
        r.defaults = req.defaults.clone();
        if cookies_blocked(&r, http_url) {
            return;
        }
        let origin_url = Url::parse(&req.origin).ok().filter(|o| o.host_str().is_some());
        self.dbsc_refresh_hop(&r, origin_url.as_ref(), hop_site(&r, origin_url.as_ref())).await;
    }

    /// What a response does for sessions: `Clear-Site-Data` ends them (§10.2), a
    /// `Secure-Session-Challenge` is kept for the next proof (§8.7), a
    /// `Secure-Session-Registration` starts one (§8.10). `credentialed`: the hop sent and stores
    /// cookies (a request without credentials takes no part). The registration completes before the
    /// response is handed on, so a page that waits for its request sees the session and its cookies.
    pub(super) async fn dbsc_response(&self, req: &Request, url: &Url, headers: &HeaderMap, credentialed: bool) {
        let active = self.shared.dbsc_active.load(Ordering::Relaxed);
        let registers = url.scheme() == "https" && headers.contains_key(dbsc::SECURE_SESSION_REGISTRATION);
        let pushes = active && headers.contains_key(dbsc::SECURE_SESSION_CHALLENGE);
        if !credentialed || !(registers || pushes) {
            return;
        }
        if req.cross_site_prefetch || req.defaults.ephemeral_cookies.is_some() || cookies_blocked(req, url) {
            return;
        }
        let origin_url = req.origin.as_deref().and_then(|o| Url::parse(o).ok());
        if pushes {
            let ctx = response_cookie_site(req, url);
            let mut state = self.dbsc_state();
            state.cache_challenges(url, ctx, headers);
        }
        if registers {
            if self.dbsc_state().keys.is_none() {
                return;
            }
            // Bounded: a server that stalls its registration endpoint delays this response once, by
            // `REGISTER_TIMEOUT` at most, and the session is not created.
            let all = async {
                for registration in dbsc::parse_registrations(headers) {
                    if !self.dbsc_register(req, origin_url.as_ref(), url, registration).await {
                        break;
                    }
                }
            };
            let _ = tokio::time::timeout(REGISTER_TIMEOUT, all).await;
        }
    }

    /// `Clear-Site-Data` ends sessions (§10.2): `"cookies"` those of the response's site, `"storage"`
    /// those scoped to its origin. Called from the one block of `run` that decides whether the header
    /// applies at all (final hop, credentialed, trustworthy, no prefetch, first-party partition), so it
    /// inherits exactly those conditions.
    pub(super) fn dbsc_end_sessions(&self, url: &Url, cookies: bool, storage: bool) {
        let Some(host) = url.host_str() else { return };
        let mut state = self.dbsc_state();
        if cookies {
            state.end_site(crate::cookies::site_of(host));
        } else if storage {
            state.end_origin(url);
        }
        self.dbsc_sync(&state);
    }

    /// §8.10, one list member. False: stop with the rest of the header (the key could not be made).
    async fn dbsc_register(
        &self,
        req: &Request,
        origin_url: Option<&Url>,
        url: &Url,
        registration: dbsc::Registration,
    ) -> bool {
        let Ok(mut endpoint) = url.join(&registration.path) else { return true };
        endpoint.set_fragment(None);
        // §8.8: the endpoint is on the site of the response that asked, and the connection is secure.
        if endpoint.scheme() != "https" || !dbsc::same_site(&endpoint, url) {
            return true;
        }
        // A site may start a handful of registrations at once and then one a second: each one is a key pair
        // and a request the server asked for.
        let site = endpoint.host_str().map(|h| crate::cookies::site_of(h).to_owned()).unwrap_or_default();
        if !self.dbsc_state().allow_registration(&site) {
            return true;
        }
        let provider = (&registration.provider_session_id, &registration.provider_url, &registration.provider_key);
        let key = match provider {
            (Some(id), Some(provider_url), Some(thumbprint)) => {
                self.dbsc_provider_key(&endpoint, id, provider_url, thumbprint).await
            }
            // Some of the three, not all: no key (§8.11).
            (None, None, None) => self.dbsc_new_key(&registration.algs).await,
            _ => None,
        };
        let Some(key) = key else { return false };
        let now = crate::cookies::now_secs() as u64;
        let proof = if registration.challenge.is_some() || registration.authorization.is_some() {
            dbsc::make_jwt(
                &*key,
                true,
                endpoint.as_str(),
                registration.challenge.as_deref(),
                registration.authorization.as_deref(),
                None,
                now,
            )
        } else {
            None
        };
        let Some(answer) = self.dbsc_post(req, origin_url, &endpoint, None, proof.as_deref()).await else { return true };
        // 403 (a challenge is not answered at registration), other errors and redirects: no session.
        if !answer.status.is_success() {
            return true;
        }
        let Some(parsed) = dbsc::parse_instructions(&answer.body) else { return true };
        let Some(resolved) = dbsc::validate(&parsed, &endpoint, None) else { return true };
        if resolved.needs_well_known && !self.dbsc_allows_registering(&resolved.scope_origin, &endpoint).await {
            return true;
        }
        let Some(session) = dbsc::build_session(parsed, resolved, &endpoint, key, None) else { return true };
        // §8.9: kept only if the response could set one of the credentials' cookies.
        if !session.credentials.iter().any(|c| c.settable(&endpoint, answer.ctx)) {
            return true;
        }
        let mut state = self.dbsc_state();
        // A site's own oldest session makes way at its cap; at the global cap a new one is refused.
        if !state.make_room(&session.site, &session.id) {
            return true;
        }
        let observed = session.observed(self.shared.epoch);
        state.put(session);
        state.cache_challenges(&endpoint, answer.ctx, &answer.headers);
        self.dbsc_sync(&state);
        drop(state);
        let observer = self.shared.dbsc_observer.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(observer) = observer {
            observer(observed);
        }
        true
    }

    /// A new key pair for the first algorithm of the header the embedder supports. Generating one
    /// takes a while (RSA): off the I/O thread's task.
    async fn dbsc_new_key(&self, algs: &[String]) -> Option<Arc<dyn dbsc::SessionKey>> {
        let factory = self.dbsc_state().keys.clone()?;
        // The server's order is not ours: ES256 (cheap) is used whenever it is offered, RSA only after it.
        let mut order: Vec<&String> = algs.iter().collect();
        order.sort_by_key(|alg| alg.as_str() != "ES256");
        for alg in order {
            let (factory, alg) = (factory.clone(), alg.clone());
            // The permit goes with the work: a registration that times out while its key is still being made
            // keeps the next one waiting until the thread is done.
            let permit = if alg == "RS256" {
                match KEYGEN.get_or_init(|| Arc::new(tokio::sync::Semaphore::new(1))).clone().acquire_owned().await {
                    Ok(permit) => Some(permit),
                    Err(_) => continue,
                }
            } else {
                None
            };
            let made = tokio::task::spawn_blocking(move || {
                let key = factory.generate(&alg);
                drop(permit);
                key
            })
            .await;
            if let Ok(Some(key)) = made {
                return Some(key);
            }
        }
        None
    }

    /// §11.6: the key of a federated registration is the provider session's, when the provider
    /// and the relying party both authorize it in their `.well-known/device-bound-sessions`.
    async fn dbsc_provider_key(
        &self,
        endpoint: &Url,
        id: &str,
        provider_url: &str,
        thumbprint: &str,
    ) -> Option<Arc<dyn dbsc::SessionKey>> {
        let provider = Url::parse(provider_url).ok()?;
        if !provider.origin().is_tuple() {
            return None;
        }
        let key = self.dbsc_state().provider_key(&provider, id, thumbprint)?;
        let provider_origin = provider.origin().ascii_serialization();
        let relying_origin = endpoint.origin().ascii_serialization();
        let provider_doc = self.dbsc_well_known(&provider).await?;
        let provider_doc = provider_doc.as_object()?;
        if provider_doc.contains_key("provider_origin") || !lists_origin(provider_doc.get("relying_origins"), &relying_origin) {
            return None;
        }
        let relying_doc = self.dbsc_well_known(endpoint).await?;
        let relying_doc = relying_doc.as_object()?;
        if relying_doc.contains_key("relying_origins")
            || relying_doc.get("provider_origin").and_then(|v| v.as_str()) != Some(provider_origin.as_str())
        {
            return None;
        }
        Some(key)
    }

    /// §8.9 step 11: the scope origin lists the registering origin.
    async fn dbsc_allows_registering(&self, scope_origin: &Url, endpoint: &Url) -> bool {
        let Some(doc) = self.dbsc_well_known(scope_origin).await else { return false };
        lists_origin(doc.get("registering_origins"), &endpoint.origin().ascii_serialization())
    }

    /// `/.well-known/device-bound-sessions` of `origin`: a 200 JSON object, fetched without credentials.
    async fn dbsc_well_known(&self, origin: &Url) -> Option<serde_json::Value> {
        let url = origin.join("/.well-known/device-bound-sessions").ok()?;
        let mut headers = HeaderMap::new();
        if let Some(ua) = self.shared.default_user_agent.clone() {
            headers.insert(header::USER_AGENT, ua);
        }
        headers.insert(header::ACCEPT, HeaderValue::from_static("application/json"));
        headers.insert(header::ACCEPT_ENCODING, HeaderValue::from_static("identity"));
        let work = async {
            let resp = self.send(Method::GET, &url, headers, &[], None).await.ok()?;
            if resp.status() != StatusCode::OK {
                return None;
            }
            let encoding = content_encoding(resp.headers()).map(Cow::into_owned);
            let body = read_whole_body(resp, encoding.as_deref(), None, MAX_BODY).await.ok()?;
            serde_json::from_slice::<serde_json::Value>(&body).ok().filter(|v| v.is_object())
        };
        tokio::time::timeout(TIMEOUT, work).await.ok().flatten()
    }

    /// §8.8: one refresh of a session, with the challenge it holds and, on a 403 that brings one,
    /// once more with that. The answer's cookies are already stored (`dbsc_post`).
    async fn dbsc_refresh(&self, req: &Request, origin_url: Option<&Url>, due: dbsc::Due) -> dbsc::Outcome {
        let mut challenge = due.challenge.clone();
        let mut retried = false;
        loop {
            let proof = challenge.as_deref().and_then(|c| {
                dbsc::make_jwt(
                    &*due.key,
                    false,
                    due.refresh_url.as_str(),
                    Some(c),
                    None,
                    Some(due.id.as_str()),
                    crate::cookies::now_secs() as u64,
                )
            });
            let Some(answer) = self.dbsc_post(req, origin_url, &due.refresh_url, Some(due.id.as_str()), proof.as_deref()).await
            else {
                return dbsc::Outcome::Failed;
            };
            let status = answer.status;
            if status == StatusCode::FORBIDDEN {
                let next = dbsc::parse_challenges(&answer.headers).into_iter().find(|(_, id)| *id == due.id);
                match next {
                    Some((c, _)) if !retried => {
                        challenge = Some(c);
                        retried = true;
                        continue;
                    }
                    _ => return dbsc::Outcome::Failed,
                }
            }
            let mut state = self.dbsc_state();
            if status.is_success() {
                // An empty body keeps the configuration; anything else replaces it, or ends the
                // session (`continue: false`, another identifier, an invalid document).
                if !answer.body.iter().all(u8::is_ascii_whitespace) {
                    let replacement = dbsc::parse_instructions(&answer.body).and_then(|parsed| {
                        let resolved = dbsc::validate(&parsed, &due.refresh_url, Some(due.id.as_str()))?;
                        Some((parsed, resolved))
                    });
                    match replacement {
                        Some((parsed, resolved)) => {
                            if let Some(session) = state.find(&due.site, &due.id) {
                                session.reconfigure(parsed, resolved, &due.refresh_url);
                            }
                        }
                        None => state.end(&due.site, &due.id),
                    }
                }
                state.cache_challenges(&due.refresh_url, answer.ctx, &answer.headers);
            } else if status.is_client_error() && !matches!(status.as_u16(), 407 | 429) {
                // A refusal the server will not take back (§8.8).
                state.end(&due.site, &due.id);
            }
            self.dbsc_sync(&state);
            return if status.is_success() {
                dbsc::Outcome::Ok
            } else if status == StatusCode::TOO_MANY_REQUESTS {
                dbsc::Outcome::RateLimited
            } else {
                dbsc::Outcome::Failed
            };
        }
    }

    /// The POST of a registration (no session id) or a refresh, in the context of `req`.
    async fn dbsc_post(
        &self,
        req: &Request,
        origin_url: Option<&Url>,
        url: &Url,
        session_id: Option<&str>,
        proof: Option<&str>,
    ) -> Option<Answer> {
        let mut r = req.clone();
        let refresh_origin;
        let mut origin_url = origin_url;
        if session_id.is_some() {
            // A refresh is the user agent's own, first-party request to the session's site: whoever's
            // request waits for it (a cross-site frame, another origin), its cookies, its `Set-Cookie`
            // and its answer do not depend on them. Otherwise a third party could make it fail (a Lax
            // refresh cookie left off) and end the session for everyone.
            dbsc::make_first_party(&mut r, url);
            refresh_origin = r.origin.as_deref().and_then(|o| Url::parse(o).ok());
            origin_url = refresh_origin.as_ref();
        }
        r.method = Method::POST;
        r.url = url.clone();
        r.headers = HeaderMap::new();
        r.body = None;
        r.destination = Destination::Fetch;
        r.mode = RequestMode::Cors;
        r.credentials = Credentials::Include;
        r.redirect = RedirectMode::Manual;
        r.referrer = None;
        r.timing_origin = None;
        r.skip_interception = true;
        r.blob = None;
        r.body_from_stream = false;
        r.csp = None;
        r.cross_site_prefetch = false;
        r.deferred_cookies = None;
        r.prefetch_redirect_stop = None;
        r.integrity = String::new();
        r.keepalive = false;
        let same_origin = r.origin.is_none() || origin_url.is_some_and(|o| cors::same_origin(o, url));
        let mut headers =
            self.shared.build_headers(&self.cookies, &r, None, origin_url, false, hop_site(&r, origin_url), same_origin, false, false);
        headers.insert(header::ACCEPT_ENCODING, HeaderValue::from_static("identity"));
        if let Some(id) = session_id {
            headers.insert(dbsc::SEC_SECURE_SESSION_ID, HeaderValue::from_str(id).ok()?);
        }
        if let Some(proof) = proof {
            headers.insert(dbsc::SECURE_SESSION_RESPONSE, HeaderValue::from_str(proof).ok()?);
        }
        let work = async {
            let mut resp = self.send(Method::POST, url, headers, &[], None).await.ok()?;
            let status = resp.status();
            let resp_headers = own_headers(std::mem::take(resp.headers_mut()));
            // The answer's cookies count whatever its status: a 403 can set cookies too.
            self.store_cookies(&r, url, &resp_headers, true);
            let ctx = response_cookie_site(&r, url);
            let encoding = content_encoding(&resp_headers).map(Cow::into_owned);
            let body = read_whole_body(resp, encoding.as_deref(), None, MAX_BODY).await.ok()?;
            Some(Answer { status, headers: resp_headers, body, ctx })
        };
        tokio::time::timeout(TIMEOUT, work).await.ok().flatten()
    }
}
