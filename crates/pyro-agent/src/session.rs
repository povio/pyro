//! Browser session state and command execution over CDP / `Pyro.run`.

use std::collections::{HashMap, VecDeque};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::annotate::{annotate_png, annotate_rgba, AnnotationBox};
use crate::cdp_client::{CdpClient, CdpEvent};
use crate::profiles::{
    default_profile_dir, delete_profile, list_profiles, load_profile, load_state_file, save_profile,
    save_state_file, OriginStorage, StorageEntry, StorageState,
};
use crate::protocol::{CommandRequest, CommandResponse, SessionInitConfig};
use crate::security::SecurityGuard;
use crate::snapshot::{diff_snapshots, render_snapshot, RefInfo, SnapshotOptions};

const CONSOLE_LIMIT: usize = 500;
const REQUEST_LIMIT: usize = 500;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConsoleItem {
    pub level: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkItem {
    pub request_id: String,
    pub method: String,
    pub url: String,
    pub resource_type: String,
    pub status: Option<u64>,
    pub failure: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DialogState {
    pub dialog_type: String,
    pub message: String,
    pub default_prompt: Option<String>,
}

#[derive(Debug, Clone)]
pub struct TabState {
    pub target_id: String,
    pub session_id: String,
    pub url: String,
    pub title: String,
    pub frame_selector: Option<String>,
    pub last_snapshot: Option<String>,
    pub refs: HashMap<String, RefInfo>,
    pub console: VecDeque<ConsoleItem>,
    pub console_errors_seen: usize,
    pub network: VecDeque<NetworkItem>,
    pub dialog: Option<DialogState>,
}

impl TabState {
    fn new(target_id: String, session_id: String) -> Self {
        Self {
            target_id,
            session_id,
            url: "about:blank".into(),
            title: String::new(),
            frame_selector: None,
            last_snapshot: None,
            refs: HashMap::new(),
            console: VecDeque::new(),
            console_errors_seen: 0,
            network: VecDeque::new(),
            dialog: None,
        }
    }
}

/// Bounded per-session network event queue with O(1) `request_id` lookup.
#[derive(Default)]
struct LiveNetworkQueue {
    items: VecDeque<NetworkItem>,
    base_seq: usize,
    by_id: HashMap<String, usize>,
}

impl LiveNetworkQueue {
    fn push(&mut self, item: NetworkItem) {
        if self.items.len() >= REQUEST_LIMIT {
            if let Some(evicted) = self.items.pop_front() {
                let evicted_seq = self.base_seq;
                self.base_seq += 1;
                if self.by_id.get(&evicted.request_id) == Some(&evicted_seq) {
                    self.by_id.remove(&evicted.request_id);
                }
            }
        }
        let seq = self.base_seq + self.items.len();
        if !item.request_id.is_empty() {
            self.by_id.insert(item.request_id.clone(), seq);
        }
        self.items.push_back(item);
    }

    #[inline]
    fn get_mut_by_id(&mut self, req_id: &str) -> Option<&mut NetworkItem> {
        let &seq = self.by_id.get(req_id)?;
        let idx = seq.checked_sub(self.base_seq)?;
        self.items.get_mut(idx)
    }

    fn drain_into(&mut self, dst: &mut VecDeque<NetworkItem>) {
        while let Some(item) = self.items.pop_front() {
            if dst.len() >= REQUEST_LIMIT {
                dst.pop_front();
            }
            dst.push_back(item);
        }
        self.base_seq = 0;
        self.by_id.clear();
    }
}

/// Shared event state updated asynchronously by the CDP event listener task.
#[derive(Default)]
struct LiveEvents {
    console_by_session: HashMap<String, VecDeque<ConsoleItem>>,
    network_by_session: HashMap<String, LiveNetworkQueue>,
    dialog_by_session: HashMap<String, Option<DialogState>>,
    pending_events: Vec<String>,
    new_targets: Vec<(String, String)>, // (target_id, url)
}

struct ExtractedSnapshot {
    text: String,
    refs: Value,
    truncated: bool,
}

fn is_handled_cdp_event(method: &str) -> bool {
    matches!(
        method,
        "Runtime.consoleAPICalled"
            | "Runtime.exceptionThrown"
            | "Network.requestWillBeSent"
            | "Network.responseReceived"
            | "Network.loadingFailed"
            | "Page.javascriptDialogOpening"
            | "Page.javascriptDialogClosed"
            | "Target.targetCreated"
            | "Fetch.requestPaused"
    )
}

pub struct AgentSession {
    cdp: CdpClient,
    pub init: SessionInitConfig,
    pub guard: SecurityGuard,
    browser_context_id: Option<String>,
    tabs: Vec<TabState>,
    active_tab: usize,
    viewport: (u32, u32),
    dpr: f64,
    user_agent: Option<String>,
    profile_dir: PathBuf,
    live: Arc<Mutex<LiveEvents>>,
    action_timeout_ms: u64,
    navigation_timeout_ms: u64,
}

impl AgentSession {
    pub async fn connect(
        ws_url: &str,
        init: SessionInitConfig,
        guard: SecurityGuard,
    ) -> Result<Self, String> {
        let cdp = CdpClient::connect_with_filter(ws_url, Some(is_handled_cdp_event)).await?;
        let live = Arc::new(Mutex::new(LiveEvents::default()));

        // Subscribe to CDP events (console, errors, network, dialogs, popups, origin fetch guard).
        let mut rx = cdp.subscribe();
        let live_bg = live.clone();
        let cdp_bg = cdp.clone();
        let origins_bg = guard.origins.clone();
        tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(ev) => handle_cdp_event(ev, &live_bg, &cdp_bg, &origins_bg),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        });

        let mut viewport = init.viewport.unwrap_or((1280, 720));
        let mut dpr = init.device_scale_factor.unwrap_or(1.0);
        let mut user_agent = init.user_agent.clone();
        let profile_dir = init
            .profile_dir
            .as_deref()
            .map(PathBuf::from)
            .unwrap_or_else(default_profile_dir);

        // Load initial --profile up front so viewport/dpr/user-agent are applied once on tab creation.
        let initial_profile_state = if let Some(ref profile_name) = init.profile {
            let (state, identity) = load_profile(&profile_dir, profile_name)?;
            if let Some(id_cfg) = identity {
                if let Some(vp) = id_cfg.viewport {
                    viewport = (vp.width, vp.height);
                }
                if let Some(scale) = id_cfg.device_scale_factor {
                    dpr = scale;
                }
                if let Some(ua) = id_cfg.user_agent {
                    user_agent = Some(ua);
                }
            }
            Some(state)
        } else {
            None
        };

        let mut session = Self {
            cdp,
            action_timeout_ms: init.action_timeout_ms.unwrap_or(5_000),
            navigation_timeout_ms: init.navigation_timeout_ms.unwrap_or(60_000),
            user_agent,
            init,
            guard,
            browser_context_id: None,
            tabs: Vec::new(),
            active_tab: 0,
            viewport,
            dpr,
            profile_dir,
            live,
        };

        // Enable target discovery and create an isolated browser context concurrently.
        let mut ctx_params = json!({});
        if let Some(ref proxy) = session.init.proxy {
            ctx_params["proxyServer"] = Value::String(proxy.clone());
        }
        let (_, ctx_res) = tokio::join!(
            session
                .cdp
                .send("Target.setDiscoverTargets", json!({ "discover": true }), None),
            session
                .cdp
                .send("Target.createBrowserContext", ctx_params, None),
        );
        if let Ok(res) = ctx_res {
            session.browser_context_id = res
                .get("browserContextId")
                .and_then(Value::as_str)
                .map(String::from);
        }

        // Open initial tab.
        session.create_tab("about:blank").await?;

        if let Some(state) = initial_profile_state {
            session.apply_storage_state(&state).await?;
        }

        Ok(session)
    }

    pub fn active_url(&self) -> String {
        self.tabs
            .get(self.active_tab)
            .map(|t| t.url.clone())
            .unwrap_or_default()
    }

    async fn create_tab(&mut self, url: &str) -> Result<usize, String> {
        let mut params = json!({ "url": url });
        if let Some(ref ctx_id) = self.browser_context_id {
            params["browserContextId"] = Value::String(ctx_id.clone());
        }
        let created = self.cdp.send("Target.createTarget", params, None).await?;
        let target_id = created
            .get("targetId")
            .and_then(Value::as_str)
            .ok_or("Target.createTarget missing targetId")?
            .to_string();
        let attached = self
            .cdp
            .send(
                "Target.attachToTarget",
                json!({ "targetId": target_id, "flatten": true }),
                None,
            )
            .await?;
        let session_id = attached
            .get("sessionId")
            .and_then(Value::as_str)
            .ok_or("Target.attachToTarget missing sessionId")?
            .to_string();

        let (w, h) = self.viewport;
        let origins_active = self.guard.origins.is_active();
        let ua_opt = self.user_agent.as_deref();
        let sid = session_id.as_str();
        let (_, _, _, _, _, _) = tokio::join!(
            self.cdp.send("Page.enable", json!({}), Some(sid)),
            self.cdp.send("Runtime.enable", json!({}), Some(sid)),
            self.cdp.send("Network.enable", json!({}), Some(sid)),
            async {
                if origins_active {
                    let _ = self
                        .cdp
                        .send(
                            "Fetch.enable",
                            json!({ "patterns": [{ "urlPattern": "*", "requestStage": "Request" }] }),
                            Some(sid),
                        )
                        .await;
                }
            },
            self.cdp.send(
                "Emulation.setDeviceMetricsOverride",
                json!({
                    "width": w,
                    "height": h,
                    "deviceScaleFactor": self.dpr,
                    "mobile": false
                }),
                Some(sid),
            ),
            async {
                if let Some(ua) = ua_opt {
                    let _ = self
                        .cdp
                        .send("Emulation.setUserAgentOverride", json!({ "userAgent": ua }), Some(sid))
                        .await;
                }
            },
        );

        let idx = self.tabs.len();
        self.tabs.push(TabState::new(target_id, session_id));
        self.active_tab = idx;
        Ok(idx)
    }

    async fn apply_tab_emulation(&self, idx: usize) -> Result<(), String> {
        let sid = self.tabs[idx].session_id.as_str();
        let (w, h) = self.viewport;
        let ua_opt = self.user_agent.as_deref();
        let (_, _) = tokio::join!(
            self.cdp.send(
                "Emulation.setDeviceMetricsOverride",
                json!({
                    "width": w,
                    "height": h,
                    "deviceScaleFactor": self.dpr,
                    "mobile": false
                }),
                Some(sid),
            ),
            async {
                if let Some(ua) = ua_opt {
                    let _ = self
                        .cdp
                        .send(
                            "Emulation.setUserAgentOverride",
                            json!({ "userAgent": ua }),
                            Some(sid),
                        )
                        .await;
                }
            },
        );
        Ok(())
    }

    fn current_sid(&self) -> Result<String, String> {
        self.tabs
            .get(self.active_tab)
            .map(|t| t.session_id.clone())
            .ok_or_else(|| "no active tab".into())
    }

    async fn sync_live_state(&mut self) -> (Vec<String>, Vec<String>, Option<String>) {
        let mut new_errors = Vec::new();
        let mut modal = None;

        let (mut events, new_targets) = {
            let mut live = self.live.lock().unwrap();
            let events = std::mem::take(&mut live.pending_events);
            let new_targets = std::mem::take(&mut live.new_targets);
            if new_targets.is_empty() {
                Self::drain_active_tab_live(&mut live, &mut self.tabs, self.active_tab, &mut new_errors, &mut modal);
                return (events, new_errors, modal);
            }
            (events, new_targets)
        };

        for (tid, url) in new_targets {
            if self.tabs.iter().any(|t| t.target_id == tid) {
                continue;
            }
            if let Ok(att) = self
                .cdp
                .send(
                    "Target.attachToTarget",
                    json!({ "targetId": tid, "flatten": true }),
                    None,
                )
                .await
            {
                if let Some(sid) = att.get("sessionId").and_then(Value::as_str) {
                    let (_, _, _) = tokio::join!(
                        self.cdp.send("Page.enable", json!({}), Some(sid)),
                        self.cdp.send("Runtime.enable", json!({}), Some(sid)),
                        self.cdp.send("Network.enable", json!({}), Some(sid)),
                    );
                    let mut tab = TabState::new(tid, sid.to_string());
                    tab.url = url.clone();
                    let new_idx = self.tabs.len();
                    self.tabs.push(tab);
                    events.push(format!("New tab [{new_idx}]: {url}"));
                }
            }
        }

        let mut live = self.live.lock().unwrap();
        Self::drain_active_tab_live(&mut live, &mut self.tabs, self.active_tab, &mut new_errors, &mut modal);
        (events, new_errors, modal)
    }

    fn drain_active_tab_live(
        live: &mut LiveEvents,
        tabs: &mut [TabState],
        active_tab: usize,
        new_errors: &mut Vec<String>,
        modal: &mut Option<String>,
    ) {
        if let Some(tab) = tabs.get_mut(active_tab) {
            if let Some(q) = live.console_by_session.get_mut(&tab.session_id) {
                while let Some(item) = q.pop_front() {
                    if item.level == "error" {
                        new_errors.push(item.text.clone());
                    }
                    if tab.console.len() >= CONSOLE_LIMIT {
                        tab.console.pop_front();
                    }
                    tab.console.push_back(item);
                }
            }
            if let Some(q) = live.network_by_session.get_mut(&tab.session_id) {
                q.drain_into(&mut tab.network);
            }
            if let Some(dlg) = live.dialog_by_session.get(&tab.session_id) {
                tab.dialog = dlg.clone();
            }
            if let Some(ref d) = tab.dialog {
                *modal = Some(format!(
                    "Open {} dialog: \"{}\". Answer with `pyro dialog accept` or `pyro dialog dismiss`.",
                    d.dialog_type, d.message
                ));
            }
        }
    }

    fn meta_eval_step() -> Value {
        json!({
            "eval": {
                "expression": "({ url: location.href, title: document.title || '' })",
                "as": "meta",
                "timeout": 2000
            }
        })
    }

    fn snapshot_read_step(&self, selector: Option<&str>) -> Value {
        self.snapshot_read_step_with_opts(
            selector,
            &SnapshotOptions { interactive: true, ..Default::default() },
            false,
        )
    }

    fn snapshot_read_step_with_opts(
        &self,
        selector: Option<&str>,
        opts: &SnapshotOptions,
        include_boxes: bool,
    ) -> Value {
        let mut loc = json!({ "css": selector.unwrap_or("body") });
        if let Some(tab) = self.tabs.get(self.active_tab) {
            if let Some(ref frame_sel) = tab.frame_selector {
                loc["frame"] = json!({ "css": frame_sel });
            }
        }
        if self.init.ws.is_none() {
            let mut agent = json!({
                "interactive": opts.interactive,
                "compact": opts.compact,
            });
            if let Some(d) = opts.depth {
                agent["depth"] = json!(d);
            }
            if let Some(m) = opts.max_chars {
                agent["maxChars"] = json!(m);
            }
            if include_boxes {
                agent["includeBoxes"] = json!(true);
            }
            json!({
                "read": {
                    "locator": loc,
                    "read": "aria",
                    "mode": "agent",
                    "agent": agent,
                    "as": "tree",
                    "timeout": self.action_timeout_ms
                }
            })
        } else {
            json!({
                "read": {
                    "locator": loc,
                    "read": "aria",
                    "mode": "ai",
                    "as": "tree",
                    "timeout": self.action_timeout_ms
                }
            })
        }
    }

    fn apply_meta_from_reads(&mut self, res: &Value) -> (String, String) {
        if let Some(meta) = res.pointer("/reads/meta") {
            let url = meta.get("url").and_then(Value::as_str).unwrap_or("").to_string();
            let title = meta.get("title").and_then(Value::as_str).unwrap_or("").to_string();
            if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                tab.url = url.clone();
                tab.title = title.clone();
            }
            return (url, title);
        }
        self.tabs
            .get(self.active_tab)
            .map(|t| (t.url.clone(), t.title.clone()))
            .unwrap_or_default()
    }

    fn extract_snapshot_from_reads(
        &mut self,
        res: &mut Value,
        opts: &SnapshotOptions,
        need_refs: bool,
    ) -> Result<ExtractedSnapshot, String> {
        let tree = res
            .pointer_mut("/reads/tree")
            .ok_or("snapshot returned no ARIA tree")?;
        if let Some(err) = tree.get("error").and_then(Value::as_str) {
            return Err(err.to_string());
        }
        if let Some(obj) = tree.as_object_mut() {
            if matches!(obj.get("text"), Some(Value::String(_))) {
                let text = match obj.remove("text") {
                    Some(Value::String(s)) => s,
                    _ => unreachable!(),
                };
                let truncated = obj.get("truncated").and_then(Value::as_bool).unwrap_or(false);
                let refs = if need_refs {
                    obj.remove("refs")
                        .unwrap_or_else(|| Value::Object(serde_json::Map::new()))
                } else {
                    Value::Null
                };
                return Ok(ExtractedSnapshot { text, refs, truncated });
            }
        }
        let rendered = render_snapshot(tree, opts);
        let refs = if need_refs {
            serde_json::to_value(&rendered.refs).unwrap_or_else(|_| Value::Object(serde_json::Map::new()))
        } else {
            Value::Null
        };
        Ok(ExtractedSnapshot {
            text: rendered.text,
            refs,
            truncated: rendered.truncated,
        })
    }

    async fn refresh_url_and_title(&mut self) -> (String, String) {
        let Ok(sid) = self.current_sid() else {
            return (String::new(), String::new());
        };
        let res = self
            .cdp
            .send(
                "Pyro.run",
                json!({ "steps": [Self::meta_eval_step()] }),
                Some(&sid),
            )
            .await;
        if let Ok(v) = res {
            return self.apply_meta_from_reads(&v);
        }
        self.tabs
            .get(self.active_tab)
            .map(|t| (t.url.clone(), t.title.clone()))
            .unwrap_or_default()
    }

    /// Build a `Pyro.run` Locator JSON object from a target string (`@e12`, `e12`, or CSS selector).
    fn target_locator(&self, target: &str) -> Value {
        let mut loc = if let Some(ref_id) = parse_ref_token(target) {
            json!({ "ariaRef": ref_id })
        } else {
            json!({ "css": target })
        };
        if let Some(tab) = self.tabs.get(self.active_tab) {
            if let Some(ref frame_sel) = tab.frame_selector {
                loc["frame"] = json!({ "css": frame_sel });
            }
        }
        loc
    }

    /// Execute a single CLI command against this session.
    pub async fn execute(&mut self, req: &CommandRequest) -> CommandResponse {
        let id = req.id;
        let cmd = req.cmd.as_str();
        let cwd = req.cwd.as_deref().map(Path::new);

        let result = match cmd {
            "open" | "goto" => self.cmd_open(id, &req.args).await,
            "back" => self.cmd_history(id, -1, &req.args).await,
            "forward" => self.cmd_history(id, 1, &req.args).await,
            "reload" => self.cmd_reload(id, &req.args).await,
            "snapshot" => self.cmd_snapshot(id, &req.args).await,
            "diff" => self.cmd_diff(id, &req.args).await,
            "click" | "dblclick" | "hover" | "focus" | "blur" | "check" | "uncheck" => {
                self.cmd_simple_act(id, cmd, &req.args).await
            }
            "fill" | "type" | "press" | "select" => self.cmd_value_act(id, cmd, &req.args).await,
            "drag" => self.cmd_drag(id, &req.args).await,
            "scroll" => self.cmd_scroll(id, &req.args).await,
            "scrollintoview" => self.cmd_scrollintoview(id, &req.args).await,
            "upload" => self.cmd_upload(id, &req.args, cwd).await,
            "dialog" => self.cmd_dialog(id, &req.args).await,
            "find" => self.cmd_find(id, &req.args).await,
            "get" => self.cmd_get(id, &req.args).await,
            "is" => self.cmd_is(id, &req.args).await,
            "wait" => self.cmd_wait(id, &req.args).await,
            "eval" => self.cmd_eval(id, &req.args).await,
            "screenshot" => self.cmd_screenshot(id, &req.args, cwd).await,
            "pdf" => self.cmd_pdf(id, &req.args, cwd).await,
            "tab" => self.cmd_tab(id, &req.args).await,
            "frame" => self.cmd_frame(id, &req.args).await,
            "resize" => self.cmd_resize(id, &req.args).await,
            "set" => self.cmd_set(id, &req.args).await,
            "console" => self.cmd_console(id, &req.args).await,
            "errors" => self.cmd_errors(id, &req.args).await,
            "network" => self.cmd_network(id, &req.args).await,
            "cookies" => self.cmd_cookies(id, &req.args).await,
            "storage" => self.cmd_storage(id, &req.args).await,
            "state" => self.cmd_state(id, &req.args, cwd).await,
            "profile" => self.cmd_profile(id, &req.args).await,
            other => Err(format!("unknown command '{other}'")),
        };

        let (events, errors, modal) = self.sync_live_state().await;
        let mut resp = match result {
            Ok(r) => r,
            Err(e) => CommandResponse::err(id, 1, e),
        };
        resp.events = events;
        resp.errors = errors;
        resp.modal = modal;
        resp
    }

    async fn cmd_open(&mut self, id: u64, args: &Value) -> Result<CommandResponse, String> {
        self.guard.caps.require("core", "open")?;
        let raw_url = args.get("url").and_then(Value::as_str).ok_or("open requires a URL")?;
        let url = normalize_url(raw_url);
        self.guard.origins.check(&url)?;
        let sid = self.current_sid()?;
        let timeout = args
            .get("timeout")
            .and_then(Value::as_u64)
            .unwrap_or(self.navigation_timeout_ms);

        let want_snapshot = args.get("snapshot").and_then(Value::as_bool) == Some(true);
        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
            tab.frame_selector = None;
            tab.refs.clear();
        }
        let mut steps = vec![
            json!({ "goto": { "url": url, "timeout": timeout } }),
            json!({ "idle": { "timeout": timeout.min(10_000) } }),
            Self::meta_eval_step(),
        ];
        if want_snapshot {
            steps.push(self.snapshot_read_step(None));
        }

        let mut res = self
            .cdp
            .send("Pyro.run", json!({ "steps": steps }), Some(&sid))
            .await?;

        let (final_url, title) = self.apply_meta_from_reads(&res);
        let mut text = if title.is_empty() {
            format!("Opened {final_url}")
        } else {
            format!("Opened {final_url} — \"{title}\"")
        };
        let mut data = json!({ "url": final_url, "title": title });
        if want_snapshot {
            let snap = self.extract_snapshot_from_reads(
                &mut res,
                &SnapshotOptions { interactive: true, ..Default::default() },
                false,
            )?;
            text.push_str("\n\n");
            text.push_str(&snap.text);
            data["snapshot"] = Value::String(snap.text);
        }
        Ok(CommandResponse::ok_untrusted(id, text, data))
    }

    async fn cmd_history(&mut self, id: u64, delta: i32, args: &Value) -> Result<CommandResponse, String> {
        self.guard.caps.require("core", if delta < 0 { "back" } else { "forward" })?;
        let sid = self.current_sid()?;
        let expr = if delta < 0 { "history.back()" } else { "history.forward()" };
        let want_snapshot = args.get("snapshot").and_then(Value::as_bool) == Some(true);
        let mut steps = vec![
            json!({ "eval": { "expression": expr, "timeout": self.action_timeout_ms } }),
            json!({ "idle": { "timeout": self.action_timeout_ms } }),
            Self::meta_eval_step(),
        ];
        if want_snapshot {
            steps.push(self.snapshot_read_step(None));
        }
        let mut res = self
            .cdp
            .send("Pyro.run", json!({ "steps": steps }), Some(&sid))
            .await?;
        let (url, title) = self.apply_meta_from_reads(&res);
        let verb = if delta < 0 { "Back" } else { "Forward" };
        let mut text = format!("{verb} -> {url}");
        let mut data = json!({ "url": url, "title": title });
        if want_snapshot {
            let snap = self.extract_snapshot_from_reads(
                &mut res,
                &SnapshotOptions { interactive: true, ..Default::default() },
                false,
            )?;
            text.push_str("\n\n");
            text.push_str(&snap.text);
            data["snapshot"] = Value::String(snap.text);
        }
        Ok(CommandResponse::ok(id, text, data))
    }

    async fn cmd_reload(&mut self, id: u64, args: &Value) -> Result<CommandResponse, String> {
        self.guard.caps.require("core", "reload")?;
        let sid = self.current_sid()?;
        let timeout = args
            .get("timeout")
            .and_then(Value::as_u64)
            .unwrap_or(self.navigation_timeout_ms);
        let res = self
            .cdp
            .send(
                "Pyro.run",
                json!({
                    "steps": [
                        { "reload": { "timeout": timeout } },
                        { "idle": { "timeout": timeout.min(10_000) } },
                        Self::meta_eval_step()
                    ]
                }),
                Some(&sid),
            )
            .await?;
        let (url, title) = self.apply_meta_from_reads(&res);
        Ok(CommandResponse::ok(
            id,
            format!("Reloaded {url}"),
            json!({ "url": url, "title": title }),
        ))
    }

    async fn take_snapshot(
        &mut self,
        opts: &SnapshotOptions,
        selector: Option<&str>,
        need_refs: bool,
    ) -> Result<ExtractedSnapshot, String> {
        let sid = self.current_sid()?;
        let step = self.snapshot_read_step_with_opts(selector, opts, false);
        let mut res = self
            .cdp
            .send("Pyro.run", json!({ "steps": [step] }), Some(&sid))
            .await?;
        self.extract_snapshot_from_reads(&mut res, opts, need_refs)
    }

    fn parse_annotation_boxes(res: &Value, scale: f64) -> Vec<AnnotationBox> {
        let mut boxes = Vec::new();
        if let Some(arr) = res.pointer("/reads/tree/boxes").and_then(Value::as_array) {
            boxes.reserve(arr.len());
            for b in arr {
                let w = b.get("width").and_then(Value::as_f64).unwrap_or(0.0);
                let h = b.get("height").and_then(Value::as_f64).unwrap_or(0.0);
                if w > 0.0 && h > 0.0 {
                    boxes.push(AnnotationBox {
                        label: b.get("ref").and_then(Value::as_str).unwrap_or("").to_string(),
                        x: b.get("x").and_then(Value::as_f64).unwrap_or(0.0) * scale,
                        y: b.get("y").and_then(Value::as_f64).unwrap_or(0.0) * scale,
                        width: w * scale,
                        height: h * scale,
                    });
                }
            }
        }
        boxes
    }

    async fn cmd_snapshot(&mut self, id: u64, args: &Value) -> Result<CommandResponse, String> {
        self.guard.caps.require("core", "snapshot")?;
        let opts = SnapshotOptions {
            interactive: args.get("interactive").and_then(Value::as_bool).unwrap_or(false),
            compact: args.get("compact").and_then(Value::as_bool).unwrap_or(false),
            depth: args.get("depth").and_then(Value::as_u64).map(|d| d as usize),
            max_chars: args.get("maxChars").and_then(Value::as_u64).map(|m| m as usize),
        };
        let selector = args.get("selector").and_then(Value::as_str);
        let sid = self.current_sid()?;
        let mut res = self
            .cdp
            .send(
                "Pyro.run",
                json!({ "steps": [self.snapshot_read_step_with_opts(selector, &opts, false), Self::meta_eval_step()] }),
                Some(&sid),
            )
            .await?;
        let (url, title) = self.apply_meta_from_reads(&res);
        let extracted = self.extract_snapshot_from_reads(&mut res, &opts, true)?;
        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
            tab.last_snapshot = Some(extracted.text.clone());
        }
        let data = json!({
            "url": url,
            "title": title,
            "snapshot": extracted.text,
            "refs": extracted.refs,
            "truncated": extracted.truncated,
        });
        Ok(CommandResponse::ok_untrusted(id, extracted.text, data))
    }

    async fn cmd_diff(&mut self, id: u64, args: &Value) -> Result<CommandResponse, String> {
        self.guard.caps.require("core", "diff")?;
        let sub = args.get("sub").and_then(Value::as_str).unwrap_or("snapshot");
        if sub != "snapshot" {
            return Err(format!("unsupported diff target '{sub}' (expected 'snapshot')"));
        }
        let opts = SnapshotOptions {
            interactive: args.get("interactive").and_then(Value::as_bool).unwrap_or(false),
            compact: args.get("compact").and_then(Value::as_bool).unwrap_or(false),
            depth: args.get("depth").and_then(Value::as_u64).map(|d| d as usize),
            max_chars: args.get("maxChars").and_then(Value::as_u64).map(|m| m as usize),
        };
        let selector = args.get("selector").and_then(Value::as_str);
        let extracted = self.take_snapshot(&opts, selector, true).await?;
        let (diff_text, changed) = {
            let prev = self
                .tabs
                .get(self.active_tab)
                .and_then(|t| t.last_snapshot.as_deref())
                .unwrap_or("");
            diff_snapshots(prev, &extracted.text)
        };
        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
            tab.last_snapshot = Some(extracted.text);
        }
        let data = json!({
            "changed": changed,
            "diff": diff_text,
            "refs": extracted.refs,
        });
        Ok(CommandResponse::ok_untrusted(id, diff_text, data))
    }

    async fn cmd_simple_act(&mut self, id: u64, cmd: &str, args: &Value) -> Result<CommandResponse, String> {
        self.guard.caps.require("core", cmd)?;
        let target = args.get("target").and_then(Value::as_str).ok_or_else(|| format!("{cmd} requires a target"))?;
        let loc = self.target_locator(target);
        self.run_locator_act(id, cmd, loc, target, None, args).await
    }

    async fn cmd_value_act(&mut self, id: u64, cmd: &str, args: &Value) -> Result<CommandResponse, String> {
        self.guard.caps.require("core", cmd)?;
        let value = args
            .get("value")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("{cmd} requires a value"))?;

        // `press <key>` without a target sends the key to the currently focused element / page.
        if cmd == "press" && args.get("target").and_then(Value::as_str).is_none() {
            let sid = self.current_sid()?;
            let timeout = args.get("timeout").and_then(Value::as_u64).unwrap_or(self.action_timeout_ms);
            let res = self
                .cdp
                .send(
                    "Pyro.run",
                    json!({
                        "steps": [
                            { "keyboard": { "action": "press", "key": value } },
                            { "idle": { "timeout": timeout } },
                            Self::meta_eval_step()
                        ]
                    }),
                    Some(&sid),
                )
                .await?;
            let (url, title) = self.apply_meta_from_reads(&res);
            return Ok(CommandResponse::ok(
                id,
                format!("Pressed {value}"),
                json!({ "action": "press", "key": value, "url": url, "title": title }),
            ));
        }

        let target = args
            .get("target")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("{cmd} requires a target"))?;
        let loc = self.target_locator(target);
        self.run_locator_act(id, cmd, loc, target, Some(value), args).await
    }

    async fn run_locator_act(
        &mut self,
        id: u64,
        action: &str,
        locator: Value,
        target_label: &str,
        value: Option<&str>,
        args: &Value,
    ) -> Result<CommandResponse, String> {
        let sid = self.current_sid()?;
        let before_url = self.active_url();
        let timeout = args
            .get("timeout")
            .and_then(Value::as_u64)
            .unwrap_or(self.action_timeout_ms);

        let mut act = json!({
            "locator": locator,
            "action": action,
            "timeout": timeout,
        });
        if let Some(v) = value {
            act["value"] = Value::String(v.to_string());
        }
        if args.get("force").and_then(Value::as_bool) == Some(true) {
            act["force"] = Value::Bool(true);
        }
        if let Some(btn) = args.get("button").and_then(Value::as_str) {
            act["button"] = Value::String(btn.to_string());
        }

        let want_snapshot = args.get("snapshot").and_then(Value::as_bool) == Some(true);
        let mut steps = vec![json!({ "act": act }), Self::meta_eval_step()];
        if want_snapshot {
            steps.push(self.snapshot_read_step(None));
        }

        let mut res = self
            .cdp
            .send("Pyro.run", json!({ "steps": steps }), Some(&sid))
            .await
            .map_err(|e| format_action_error(target_label, &e))?;

        let (after_url, title) = self.apply_meta_from_reads(&res);
        let mut text = format!("Done: {action} {target_label}");
        if after_url != before_url {
            text.push_str(&format!("\nURL: {after_url}"));
        }
        let mut data = json!({ "action": action, "target": target_label, "url": after_url, "title": title });
        if want_snapshot {
            let snap = self.extract_snapshot_from_reads(
                &mut res,
                &SnapshotOptions { interactive: true, ..Default::default() },
                false,
            )?;
            text.push_str("\n\n");
            text.push_str(&snap.text);
            data["snapshot"] = Value::String(snap.text);
        }
        Ok(CommandResponse::ok(id, text, data))
    }

    async fn cmd_drag(&mut self, id: u64, args: &Value) -> Result<CommandResponse, String> {
        self.guard.caps.require("core", "drag")?;
        let src = args.get("source").and_then(Value::as_str).ok_or("drag requires source")?;
        let dst = args.get("target").and_then(Value::as_str).ok_or("drag requires target")?;
        let sid = self.current_sid()?;
        let timeout = args.get("timeout").and_then(Value::as_u64).unwrap_or(self.action_timeout_ms);
        self.cdp
            .send(
                "Pyro.run",
                json!({
                    "steps": [{
                        "act": {
                            "locator": self.target_locator(src),
                            "action": "drag",
                            "to": self.target_locator(dst),
                            "timeout": timeout
                        }
                    }]
                }),
                Some(&sid),
            )
            .await?;
        Ok(CommandResponse::ok(
            id,
            format!("Dragged {src} -> {dst}"),
            json!({ "source": src, "target": dst }),
        ))
    }

    async fn cmd_scroll(&mut self, id: u64, args: &Value) -> Result<CommandResponse, String> {
        self.guard.caps.require("core", "scroll")?;
        let dir = args.get("direction").and_then(Value::as_str).unwrap_or("down");
        let px = args.get("amount").and_then(Value::as_f64).unwrap_or(400.0);
        let (dx, dy) = match dir {
            "up" => (0.0, -px),
            "down" => (0.0, px),
            "left" => (-px, 0.0),
            "right" => (px, 0.0),
            other => return Err(format!("scroll direction must be up|down|left|right, got '{other}'")),
        };
        let sid = self.current_sid()?;
        if let Some(target) = args.get("target").and_then(Value::as_str) {
            self.cdp
                .send(
                    "Pyro.run",
                    json!({
                        "steps": [{
                            "act": {
                                "locator": self.target_locator(target),
                                "action": "wheel",
                                "deltaX": dx,
                                "deltaY": dy,
                                "timeout": self.action_timeout_ms
                            }
                        }]
                    }),
                    Some(&sid),
                )
                .await?;
        } else {
            self.cdp
                .send(
                    "Pyro.run",
                    json!({
                        "steps": [{
                            "eval": {
                                "expression": format!("window.scrollBy({dx}, {dy}); ({{ x: window.scrollX, y: window.scrollY }})"),
                                "as": "pos",
                                "timeout": self.action_timeout_ms
                            }
                        }]
                    }),
                    Some(&sid),
                )
                .await?;
        }
        Ok(CommandResponse::ok(
            id,
            format!("Scrolled {dir} {px}px"),
            json!({ "direction": dir, "dx": dx, "dy": dy }),
        ))
    }

    async fn cmd_scrollintoview(&mut self, id: u64, args: &Value) -> Result<CommandResponse, String> {
        self.guard.caps.require("core", "scrollintoview")?;
        let target = args.get("target").and_then(Value::as_str).ok_or("scrollintoview requires a target")?;
        let sid = self.current_sid()?;
        self.cdp
            .send(
                "Pyro.run",
                json!({
                    "steps": [{
                        "eval": {
                            "expression": "(el) => { el.scrollIntoView({ block: 'center', inline: 'center' }); return true; }",
                            "call": true,
                            "locator": self.target_locator(target),
                            "timeout": self.action_timeout_ms
                        }
                    }]
                }),
                Some(&sid),
            )
            .await?;
        Ok(CommandResponse::ok(id, format!("Scrolled {target} into view"), json!({ "target": target })))
    }

    async fn cmd_upload(&mut self, id: u64, args: &Value, cwd: Option<&Path>) -> Result<CommandResponse, String> {
        self.guard.caps.require("files", "upload")?;
        let target = args.get("target").and_then(Value::as_str).ok_or("upload requires a target")?;
        let raw_files = args
            .get("files")
            .and_then(Value::as_array)
            .ok_or("upload requires at least one file")?;
        let mut resolved = Vec::new();
        for f in raw_files {
            if let Some(s) = f.as_str() {
                let p = self.guard.resolve_upload_path(s, cwd)?;
                resolved.push(p.to_string_lossy().to_string());
            }
        }
        let sid = self.current_sid()?;
        self.cdp
            .send(
                "Pyro.run",
                json!({
                    "steps": [{
                        "act": {
                            "locator": self.target_locator(target),
                            "action": "upload",
                            "value": resolved.join("\n"),
                            "timeout": self.action_timeout_ms
                        }
                    }]
                }),
                Some(&sid),
            )
            .await?;
        Ok(CommandResponse::ok(
            id,
            format!("Uploaded {} file(s) to {target}", resolved.len()),
            json!({ "target": target, "files": resolved }),
        ))
    }

    async fn cmd_dialog(&mut self, id: u64, args: &Value) -> Result<CommandResponse, String> {
        self.guard.caps.require("core", "dialog")?;
        let action = args.get("action").and_then(Value::as_str).unwrap_or("accept");
        let accept = match action {
            "accept" => true,
            "dismiss" => false,
            other => return Err(format!("dialog action must be accept|dismiss, got '{other}'")),
        };
        let sid = self.current_sid()?;
        let mut params = json!({ "accept": accept });
        if let Some(text) = args.get("text").and_then(Value::as_str) {
            params["promptText"] = Value::String(text.to_string());
        }
        self.cdp
            .send("Page.handleJavaScriptDialog", params, Some(&sid))
            .await?;
        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
            tab.dialog = None;
        }
        Ok(CommandResponse::ok(
            id,
            format!("Dialog {action}ed"),
            json!({ "accept": accept }),
        ))
    }

    async fn cmd_find(&mut self, id: u64, args: &Value) -> Result<CommandResponse, String> {
        self.guard.caps.require("core", "find")?;
        let by = args.get("by").and_then(Value::as_str).ok_or("find requires a locator kind (role|text|label|placeholder|testid|first|last|nth)")?;
        let query = args.get("query").and_then(Value::as_str).ok_or("find requires a query")?;
        let action = args.get("action").and_then(Value::as_str).unwrap_or("click");
        let exact = args.get("exact").and_then(Value::as_bool).unwrap_or(false);

        let pattern = if exact {
            json!({ "exact": query })
        } else {
            json!(query)
        };
        let mut loc = match by {
            "role" => {
                let mut l = json!({ "role": query });
                if let Some(name) = args.get("name").and_then(Value::as_str) {
                    l["name"] = if exact { json!({ "exact": name }) } else { json!(name) };
                }
                l
            }
            "text" => json!({ "text": pattern }),
            "label" => json!({ "label": pattern }),
            "placeholder" => json!({ "placeholder": pattern }),
            "testid" => json!({ "testId": pattern }),
            "first" => json!({ "css": query, "nth": 0 }),
            "last" => json!({ "css": query, "nth": -1 }),
            "nth" => {
                let n = args.get("nth").and_then(Value::as_i64).unwrap_or(0);
                json!({ "css": query, "nth": n })
            }
            other => return Err(format!("unsupported find kind '{other}'")),
        };
        if let Some(tab) = self.tabs.get(self.active_tab) {
            if let Some(ref frame_sel) = tab.frame_selector {
                loc["frame"] = json!({ "css": frame_sel });
            }
        }
        let value = args.get("value").and_then(Value::as_str);
        if action == "text" {
            let sid = self.current_sid()?;
            let res = self
                .cdp
                .send(
                    "Pyro.run",
                    json!({ "steps": [{ "read": { "locator": loc, "read": "innerText", "as": "v", "timeout": self.action_timeout_ms } }] }),
                    Some(&sid),
                )
                .await?;
            let val = res.pointer("/reads/v").cloned().unwrap_or(Value::Null);
            let txt = val.as_str().unwrap_or("").to_string();
            return Ok(CommandResponse::ok_untrusted(id, txt.clone(), json!({ "text": txt })));
        }
        self.run_locator_act(id, action, loc, &format!("{by}={query}"), value, args)
            .await
    }

    async fn cmd_get(&mut self, id: u64, args: &Value) -> Result<CommandResponse, String> {
        self.guard.caps.require("core", "get")?;
        let what = args.get("what").and_then(Value::as_str).ok_or("get requires a property (text|html|value|attr|title|url|count|box)")?;
        let sid = self.current_sid()?;
        match what {
            "url" => {
                let (url, _) = self.refresh_url_and_title().await;
                return Ok(CommandResponse::ok(id, url.clone(), json!({ "url": url })));
            }
            "title" => {
                let (_, title) = self.refresh_url_and_title().await;
                return Ok(CommandResponse::ok_untrusted(id, title.clone(), json!({ "title": title })));
            }
            _ => {}
        }

        let target = args.get("target").and_then(Value::as_str).unwrap_or("body");
        let loc = self.target_locator(target);
        let (read_kind, prop) = match what {
            "text" => ("innerText", None),
            "html" => ("innerHtml", None),
            "value" => ("value", None),
            "count" => ("count", None),
            "box" => ("box", None),
            "attr" => {
                let attr = args.get("attr").and_then(Value::as_str).ok_or("get attr requires an attribute name")?;
                ("attribute", Some(attr))
            }
            other => return Err(format!("unknown get property '{other}'")),
        };
        let mut step = json!({
            "locator": loc,
            "read": read_kind,
            "as": "v",
            "timeout": self.action_timeout_ms,
        });
        if let Some(p) = prop {
            step["property"] = Value::String(p.to_string());
        }
        let res = self
            .cdp
            .send("Pyro.run", json!({ "steps": [{ "read": step }] }), Some(&sid))
            .await?;
        let val = res.pointer("/reads/v").cloned().unwrap_or(Value::Null);

        if what == "box" {
            let dpr = self.dpr;
            let x = val.get("x").and_then(Value::as_f64).unwrap_or(0.0);
            let y = val.get("y").and_then(Value::as_f64).unwrap_or(0.0);
            let w = val.get("width").and_then(Value::as_f64).unwrap_or(0.0);
            let h = val.get("height").and_then(Value::as_f64).unwrap_or(0.0);
            let data = json!({
                "css": { "x": x, "y": y, "width": w, "height": h },
                "device": { "x": x * dpr, "y": y * dpr, "width": w * dpr, "height": h * dpr },
                "deviceScaleFactor": dpr,
            });
            let text = format!(
                "css: ({x:.1}, {y:.1}) {w:.1}x{h:.1} | device (x{dpr}): ({:.1}, {:.1}) {:.1}x{:.1}",
                x * dpr,
                y * dpr,
                w * dpr,
                h * dpr
            );
            return Ok(CommandResponse::ok(id, text, data));
        }

        let text = match &val {
            Value::String(s) => s.clone(),
            Value::Null => String::new(),
            other => other.to_string(),
        };
        Ok(CommandResponse::ok_untrusted(id, text, json!({ what: val })))
    }

    async fn cmd_is(&mut self, id: u64, args: &Value) -> Result<CommandResponse, String> {
        self.guard.caps.require("core", "is")?;
        let what = args.get("what").and_then(Value::as_str).ok_or("is requires visible|enabled|checked")?;
        let target = args.get("target").and_then(Value::as_str).ok_or("is requires a target")?;
        let read_kind = match what {
            "visible" | "enabled" | "checked" => what,
            other => return Err(format!("unknown is predicate '{other}' (expected visible|enabled|checked)")),
        };
        let sid = self.current_sid()?;
        let res = self
            .cdp
            .send(
                "Pyro.run",
                json!({
                    "steps": [{
                        "read": {
                            "locator": self.target_locator(target),
                            "read": read_kind,
                            "as": "v",
                            "timeout": self.action_timeout_ms
                        }
                    }]
                }),
                Some(&sid),
            )
            .await?;
        let b = res.pointer("/reads/v").and_then(Value::as_bool).unwrap_or(false);
        Ok(CommandResponse::ok(
            id,
            if b { "true" } else { "false" },
            json!({ what: b }),
        ))
    }

    async fn cmd_wait(&mut self, id: u64, args: &Value) -> Result<CommandResponse, String> {
        self.guard.caps.require("core", "wait")?;
        let timeout = args.get("timeout").and_then(Value::as_u64).unwrap_or(self.action_timeout_ms);
        let sid = self.current_sid()?;

        if let Some(ms) = args.get("ms").and_then(Value::as_u64) {
            tokio::time::sleep(Duration::from_millis(ms)).await;
            return Ok(CommandResponse::ok(id, format!("Waited {ms}ms"), json!({ "waitedMs": ms })));
        }
        if let Some(text) = args.get("text").and_then(Value::as_str) {
            self.cdp
                .send(
                    "Pyro.run",
                    json!({
                        "steps": [{
                            "check": {
                                "locator": { "text": text },
                                "assert": "visible",
                                "timeout": timeout
                            }
                        }]
                    }),
                    Some(&sid),
                )
                .await?;
            return Ok(CommandResponse::ok(id, format!("Text visible: \"{text}\""), json!({ "text": text })));
        }
        if let Some(url_pat) = args.get("url").and_then(Value::as_str) {
            let expected = if url_pat.starts_with('/') && url_pat.ends_with('/') && url_pat.len() > 2 {
                json!({ "regex": &url_pat[1..url_pat.len() - 1] })
            } else {
                json!({ "regex": glob_to_regex(url_pat) })
            };
            let res = self
                .cdp
                .send(
                    "Pyro.run",
                    json!({ "steps": [{ "url": { "expected": expected, "timeout": timeout } }, Self::meta_eval_step()] }),
                    Some(&sid),
                )
                .await?;
            let (url, _) = self.apply_meta_from_reads(&res);
            return Ok(CommandResponse::ok(id, format!("URL matched: {url}"), json!({ "url": url })));
        }
        if let Some(load) = args.get("load").and_then(Value::as_str) {
            let step = match load {
                "networkidle" | "idle" => json!({ "idle": { "timeout": timeout } }),
                _ => json!({ "loaded": { "timeout": timeout } }),
            };
            self.cdp
                .send("Pyro.run", json!({ "steps": [step] }), Some(&sid))
                .await?;
            return Ok(CommandResponse::ok(id, format!("Page ready ({load})"), json!({ "load": load })));
        }
        if let Some(expr) = args.get("fn").and_then(Value::as_str) {
            let deadline = Instant::now() + Duration::from_millis(timeout);
            loop {
                let res = self
                    .cdp
                    .send(
                        "Pyro.run",
                        json!({ "steps": [{ "eval": { "expression": format!("Boolean(({expr}))"), "as": "ok", "timeout": 1000 } }] }),
                        Some(&sid),
                    )
                    .await?;
                if res.pointer("/reads/ok").and_then(Value::as_bool) == Some(true) {
                    return Ok(CommandResponse::ok(id, "Condition met", json!({ "ok": true })));
                }
                if Instant::now() >= deadline {
                    return Err(format!("wait --fn timed out after {timeout}ms"));
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        if let Some(target) = args.get("target").and_then(Value::as_str) {
            self.cdp
                .send(
                    "Pyro.run",
                    json!({
                        "steps": [{
                            "check": {
                                "locator": self.target_locator(target),
                                "assert": "visible",
                                "timeout": timeout
                            }
                        }]
                    }),
                    Some(&sid),
                )
                .await?;
            return Ok(CommandResponse::ok(id, format!("Visible: {target}"), json!({ "target": target })));
        }
        // Default: wait for page idle.
        self.cdp
            .send("Pyro.run", json!({ "steps": [{ "idle": { "timeout": timeout } }] }), Some(&sid))
            .await?;
        Ok(CommandResponse::ok(id, "Page idle", json!({ "idle": true })))
    }

    async fn cmd_eval(&mut self, id: u64, args: &Value) -> Result<CommandResponse, String> {
        self.guard.caps.require("evaluate", "eval")?;
        let expr = args.get("expression").and_then(Value::as_str).ok_or("eval requires a JS expression")?;
        let sid = self.current_sid()?;
        let timeout = args.get("timeout").and_then(Value::as_u64).unwrap_or(self.action_timeout_ms);
        let res = self
            .cdp
            .send(
                "Pyro.run",
                json!({
                    "steps": [{
                        "eval": {
                            "expression": expr,
                            "as": "v",
                            "timeout": timeout
                        }
                    }]
                }),
                Some(&sid),
            )
            .await?;
        let val = res.pointer("/reads/v").cloned().unwrap_or(Value::Null);
        let text = match &val {
            Value::String(s) => s.clone(),
            Value::Null => "null".into(),
            other => serde_json::to_string_pretty(other).unwrap_or_else(|_| other.to_string()),
        };
        Ok(CommandResponse::ok_untrusted(id, text, json!({ "result": val })))
    }

    async fn cmd_screenshot(&mut self, id: u64, args: &Value, cwd: Option<&Path>) -> Result<CommandResponse, String> {
        self.guard.caps.require("core", "screenshot")?;
        self.guard.caps.require("files", "screenshot")?;
        let path_arg = args
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or("screenshot.png");
        let out_path = self.guard.resolve_output_path(path_arg, cwd)?;

        let sid = self.current_sid()?;
        let full_page = args.get("full").and_then(Value::as_bool).unwrap_or(false);
        let annotate = args.get("annotate").and_then(Value::as_bool).unwrap_or(false);
        let scale_mode = args.get("scale").and_then(Value::as_str).unwrap_or("device");
        let element = args.get("element").and_then(Value::as_str);

        let use_raw_rgba = annotate && self.init.ws.is_none();
        let mut params = json!({ "format": if use_raw_rgba { "rgba" } else { "png" } });
        if full_page {
            params["captureBeyondViewport"] = Value::Bool(true);
        }
        if let Some(el) = element {
            let box_res = self
                .cdp
                .send(
                    "Pyro.run",
                    json!({ "steps": [{ "read": { "locator": self.target_locator(el), "read": "box", "as": "b", "timeout": self.action_timeout_ms } }] }),
                    Some(&sid),
                )
                .await?;
            let b = box_res.pointer("/reads/b").ok_or("element has no bounding box")?;
            let scale = if scale_mode == "css" { 1.0 } else { self.dpr };
            params["clip"] = json!({
                "x": b.get("x").and_then(Value::as_f64).unwrap_or(0.0),
                "y": b.get("y").and_then(Value::as_f64).unwrap_or(0.0),
                "width": b.get("width").and_then(Value::as_f64).unwrap_or(1.0),
                "height": b.get("height").and_then(Value::as_f64).unwrap_or(1.0),
                "scale": scale,
            });
        } else if let Some(clip) = args.get("clip").and_then(Value::as_str) {
            let parts: Vec<f64> = clip
                .split(',')
                .filter_map(|p| p.trim().parse::<f64>().ok())
                .collect();
            if parts.len() != 4 {
                return Err("clip must be x,y,width,height".into());
            }
            let scale = if scale_mode == "css" { 1.0 } else { self.dpr };
            params["clip"] = json!({
                "x": parts[0],
                "y": parts[1],
                "width": parts[2],
                "height": parts[3],
                "scale": scale,
            });
        }

        // Fast path for non-annotated in-process screenshots: let pyro-cdp write PNG directly to disk,
        // avoiding base64 encode + WebSocket transfer + JSON parse + base64 decode.
        let direct_path = if !annotate && self.init.ws.is_none() {
            let abs = if out_path.is_absolute() {
                Some(out_path.clone())
            } else {
                std::env::current_dir().ok().map(|d| d.join(&out_path))
            };
            abs.and_then(|p| {
                let s = p.to_str()?.to_string();
                params["path"] = Value::String(s);
                Some(p)
            })
        } else {
            None
        };

        if let Some(ref abs) = direct_path {
            // `Page.captureScreenshot` with `path` appends; truncate to 0 bytes first.
            std::fs::File::create(abs)
                .map_err(|e| format!("create '{}': {e}", abs.display()))?;
        }

        let (bytes_len, sha) = if annotate && self.init.ws.is_none() {
            let scale = if scale_mode == "css" { 1.0 } else { self.dpr };
            let box_step = self.snapshot_read_step_with_opts(
                None,
                &SnapshotOptions { interactive: true, ..Default::default() },
                true,
            );
            // Overlap screenshot capture (render thread) and ARIA box walk (browser thread).
            let (shot_res, boxes_res) = tokio::join!(
                self.cdp.send("Page.captureScreenshot", params, Some(&sid)),
                self.cdp.send("Pyro.run", json!({ "steps": [box_step] }), Some(&sid)),
            );
            let res = shot_res?;
            let boxes_val = boxes_res?;
            if let Some(err) = boxes_val.pointer("/reads/tree/error").and_then(Value::as_str) {
                return Err(err.to_string());
            }
            let boxes = Self::parse_annotation_boxes(&boxes_val, scale);
            let b64 = res
                .get("data")
                .and_then(Value::as_str)
                .ok_or("Page.captureScreenshot returned no data")?;
            let mut bytes = base64::engine::general_purpose::STANDARD
                .decode(b64)
                .map_err(|e| format!("decode screenshot base64: {e}"))?;
            let w = res.pointer("/pyro/width").and_then(Value::as_u64).unwrap_or(0) as usize;
            let h = res.pointer("/pyro/height").and_then(Value::as_u64).unwrap_or(0) as usize;
            let png = if w > 0 && h > 0 {
                annotate_rgba(&mut bytes, w, h, &boxes)?
            } else {
                annotate_png(&bytes, &boxes)?
            };
            let sha = format!("{:x}", Sha256::digest(&png));
            std::fs::write(&out_path, &png)
                .map_err(|e| format!("write '{}': {e}", out_path.display()))?;
            (png.len(), sha)
        } else {
            let res = match self.cdp.send("Page.captureScreenshot", params, Some(&sid)).await {
                Ok(r) => r,
                Err(e) => {
                    if let Some(ref abs) = direct_path {
                        let _ = std::fs::remove_file(abs);
                    }
                    return Err(e);
                }
            };
            let b64 = res.get("data").and_then(Value::as_str).unwrap_or("");
            if direct_path.is_some() && b64.is_empty() {
                let mut f = std::fs::File::open(&out_path)
                    .map_err(|e| format!("read '{}': {e}", out_path.display()))?;
                let mut hasher = Sha256::new();
                let n = std::io::copy(&mut f, &mut hasher)
                    .map_err(|e| format!("hash '{}': {e}", out_path.display()))? as usize;
                let sha = format!("{:x}", hasher.finalize());
                (n, sha)
            } else {
                if b64.is_empty() {
                    return Err("Page.captureScreenshot returned no data".into());
                }
                let mut bytes = base64::engine::general_purpose::STANDARD
                    .decode(b64)
                    .map_err(|e| format!("decode screenshot base64: {e}"))?;
                if annotate {
                    let scale = if scale_mode == "css" { 1.0 } else { self.dpr };
                    let snap = self
                        .take_snapshot(&SnapshotOptions { interactive: true, ..Default::default() }, None, true)
                        .await?;
                    let mut keys: Vec<String> = snap
                        .refs
                        .as_object()
                        .map(|m| m.keys().cloned().collect())
                        .unwrap_or_default();
                    keys.sort();
                    keys.truncate(64);
                    let mut boxes = Vec::with_capacity(keys.len());
                    if !keys.is_empty() {
                        let steps: Vec<Value> = keys
                            .iter()
                            .enumerate()
                            .map(|(i, r)| {
                                json!({
                                    "read": {
                                        "locator": { "ariaRef": r },
                                        "read": "box",
                                        "as": format!("b{i}"),
                                        "timeout": 200
                                    }
                                })
                            })
                            .collect();
                        if let Ok(bres) = self
                            .cdp
                            .send("Pyro.run", json!({ "steps": steps }), Some(&sid))
                            .await
                        {
                            if let Some(reads) = bres.get("reads").and_then(Value::as_object) {
                                for (i, r) in keys.iter().enumerate() {
                                    let key = format!("b{i}");
                                    if let Some(b) = reads.get(&key) {
                                        let w = b.get("width").and_then(Value::as_f64).unwrap_or(0.0);
                                        let h = b.get("height").and_then(Value::as_f64).unwrap_or(0.0);
                                        if w > 0.0 && h > 0.0 {
                                            boxes.push(AnnotationBox {
                                                label: format!("@{r}"),
                                                x: b.get("x").and_then(Value::as_f64).unwrap_or(0.0) * scale,
                                                y: b.get("y").and_then(Value::as_f64).unwrap_or(0.0) * scale,
                                                width: w * scale,
                                                height: h * scale,
                                            });
                                        }
                                    }
                                }
                            }
                        } else {
                            for r in &keys {
                                if let Ok(bres) = self
                                    .cdp
                                    .send(
                                        "Pyro.run",
                                        json!({ "steps": [{ "read": { "locator": { "ariaRef": r }, "read": "box", "as": "b", "timeout": 200 } }] }),
                                        Some(&sid),
                                    )
                                    .await
                                {
                                    if let Some(b) = bres.pointer("/reads/b") {
                                        let w = b.get("width").and_then(Value::as_f64).unwrap_or(0.0);
                                        let h = b.get("height").and_then(Value::as_f64).unwrap_or(0.0);
                                        if w > 0.0 && h > 0.0 {
                                            boxes.push(AnnotationBox {
                                                label: format!("@{r}"),
                                                x: b.get("x").and_then(Value::as_f64).unwrap_or(0.0) * scale,
                                                y: b.get("y").and_then(Value::as_f64).unwrap_or(0.0) * scale,
                                                width: w * scale,
                                                height: h * scale,
                                            });
                                        }
                                    }
                                }
                            }
                        }
                    }
                    bytes = annotate_png(&bytes, &boxes)?;
                }
                let sha = format!("{:x}", Sha256::digest(&bytes));
                std::fs::write(&out_path, &bytes)
                    .map_err(|e| format!("write '{}': {e}", out_path.display()))?;
                (bytes.len(), sha)
            }
        };

        let text = format!(
            "Saved screenshot: {} ({} bytes, sha256 {})",
            out_path.display(),
            bytes_len,
            &sha[..12]
        );
        Ok(CommandResponse::ok(
            id,
            text,
            json!({
                "path": out_path.to_string_lossy(),
                "bytes": bytes_len,
                "sha256": sha,
                "annotated": annotate,
                "viewport": { "width": self.viewport.0, "height": self.viewport.1 },
                "deviceScaleFactor": self.dpr,
            }),
        ))
    }

    async fn cmd_pdf(&mut self, id: u64, args: &Value, cwd: Option<&Path>) -> Result<CommandResponse, String> {
        self.guard.caps.require("files", "pdf")?;
        let path_arg = args.get("path").and_then(Value::as_str).unwrap_or("page.pdf");
        let out_path = self.guard.resolve_output_path(path_arg, cwd)?;
        let sid = self.current_sid()?;
        let res = self.cdp.send("Page.printToPDF", json!({}), Some(&sid)).await?;
        let b64 = res
            .get("data")
            .and_then(Value::as_str)
            .ok_or("Page.printToPDF returned no data")?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|e| format!("decode pdf base64: {e}"))?;
        std::fs::write(&out_path, &bytes)
            .map_err(|e| format!("write '{}': {e}", out_path.display()))?;
        Ok(CommandResponse::ok(
            id,
            format!("Saved PDF: {} ({} bytes)", out_path.display(), bytes.len()),
            json!({ "path": out_path.to_string_lossy(), "bytes": bytes.len() }),
        ))
    }

    async fn cmd_tab(&mut self, id: u64, args: &Value) -> Result<CommandResponse, String> {
        self.guard.caps.require("tabs", "tab")?;
        let sub = args.get("sub").and_then(Value::as_str).unwrap_or("list");
        match sub {
            "list" => {
                let mut lines = Vec::new();
                let mut items = Vec::new();
                for (i, t) in self.tabs.iter().enumerate() {
                    let mark = if i == self.active_tab { "*" } else { " " };
                    lines.push(format!("{mark} [{i}] {} — \"{}\"", t.url, t.title));
                    items.push(json!({ "index": i, "active": i == self.active_tab, "url": t.url, "title": t.title }));
                }
                Ok(CommandResponse::ok(id, lines.join("\n"), json!({ "tabs": items })))
            }
            "new" => {
                let url = args
                    .get("arg")
                    .and_then(Value::as_str)
                    .map(normalize_url)
                    .unwrap_or_else(|| "about:blank".into());
                if url != "about:blank" {
                    self.guard.origins.check(&url)?;
                }
                let idx = self.create_tab(&url).await?;
                if url != "about:blank" {
                    let sid = self.current_sid()?;
                    let res = self
                        .cdp
                        .send(
                            "Pyro.run",
                            json!({ "steps": [{ "goto": { "url": url, "timeout": self.navigation_timeout_ms } }, { "idle": { "timeout": 5000 } }, Self::meta_eval_step()] }),
                            Some(&sid),
                        )
                        .await?;
                    let _ = self.apply_meta_from_reads(&res);
                }
                Ok(CommandResponse::ok(
                    id,
                    format!("Opened tab [{idx}]: {url}"),
                    json!({ "index": idx, "url": url }),
                ))
            }
            "close" => {
                let idx = args
                    .get("arg")
                    .and_then(Value::as_str)
                    .and_then(|s| s.parse::<usize>().ok())
                    .unwrap_or(self.active_tab);
                if idx >= self.tabs.len() {
                    return Err(format!("tab index {idx} out of range"));
                }
                let tid = self.tabs[idx].target_id.clone();
                let _ = self.cdp.send("Target.closeTarget", json!({ "targetId": tid }), None).await;
                self.tabs.remove(idx);
                if self.tabs.is_empty() {
                    self.create_tab("about:blank").await?;
                } else if self.active_tab >= self.tabs.len() {
                    self.active_tab = self.tabs.len() - 1;
                }
                Ok(CommandResponse::ok(
                    id,
                    format!("Closed tab [{idx}]"),
                    json!({ "closed": idx, "active": self.active_tab }),
                ))
            }
            other => {
                let idx: usize = other
                    .parse()
                    .map_err(|_| format!("unknown tab subcommand '{other}' (use list|new|close|<index>)"))?;
                if idx >= self.tabs.len() {
                    return Err(format!("tab index {idx} out of range (0..{})", self.tabs.len()));
                }
                self.active_tab = idx;
                let (url, title) = self.refresh_url_and_title().await;
                Ok(CommandResponse::ok(
                    id,
                    format!("Switched to tab [{idx}]: {url}"),
                    json!({ "active": idx, "url": url, "title": title }),
                ))
            }
        }
    }

    async fn cmd_frame(&mut self, id: u64, args: &Value) -> Result<CommandResponse, String> {
        self.guard.caps.require("core", "frame")?;
        let sel = args.get("selector").and_then(Value::as_str).unwrap_or("main");
        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
            if sel == "main" {
                tab.frame_selector = None;
                return Ok(CommandResponse::ok(id, "Switched to main frame", json!({ "frame": "main" })));
            }
            tab.frame_selector = Some(sel.to_string());
        }
        Ok(CommandResponse::ok(
            id,
            format!("Scoped to frame: {sel}"),
            json!({ "frame": sel }),
        ))
    }

    async fn cmd_resize(&mut self, id: u64, args: &Value) -> Result<CommandResponse, String> {
        self.guard.caps.require("core", "resize")?;
        let w = args.get("width").and_then(Value::as_u64).ok_or("resize requires width")? as u32;
        let h = args.get("height").and_then(Value::as_u64).ok_or("resize requires height")? as u32;
        self.viewport = (w, h);
        if let Some(dpr) = args.get("dpr").and_then(Value::as_f64) {
            self.dpr = dpr;
        }
        self.apply_tab_emulation(self.active_tab).await?;
        Ok(CommandResponse::ok(
            id,
            format!("Viewport resized to {w}x{h} (dpr={})", self.dpr),
            json!({ "width": w, "height": h, "deviceScaleFactor": self.dpr }),
        ))
    }

    async fn cmd_set(&mut self, id: u64, args: &Value) -> Result<CommandResponse, String> {
        self.guard.caps.require("core", "set")?;
        let sub = args.get("sub").and_then(Value::as_str).ok_or("set requires viewport|media|ua|headers|offline")?;
        let sid = self.current_sid()?;
        match sub {
            "viewport" => {
                let w = args.get("width").and_then(Value::as_u64).ok_or("set viewport requires width")? as u32;
                let h = args.get("height").and_then(Value::as_u64).ok_or("set viewport requires height")? as u32;
                self.viewport = (w, h);
                if let Some(dpr) = args.get("dpr").and_then(Value::as_f64) {
                    self.dpr = dpr;
                }
                self.apply_tab_emulation(self.active_tab).await?;
                Ok(CommandResponse::ok(id, format!("Viewport set to {w}x{h}"), json!({ "width": w, "height": h })))
            }
            "media" => {
                let scheme = args.get("value").and_then(Value::as_str).unwrap_or("dark");
                self.cdp
                    .send(
                        "Emulation.setEmulatedMedia",
                        json!({ "features": [{ "name": "prefers-color-scheme", "value": scheme }] }),
                        Some(&sid),
                    )
                    .await?;
                Ok(CommandResponse::ok(id, format!("Color scheme set to {scheme}"), json!({ "colorScheme": scheme })))
            }
            "ua" => {
                let ua = args.get("value").and_then(Value::as_str).ok_or("set ua requires a user-agent string")?;
                self.user_agent = Some(ua.to_string());
                self.apply_tab_emulation(self.active_tab).await?;
                Ok(CommandResponse::ok(id, format!("User-Agent set"), json!({ "userAgent": ua })))
            }
            "headers" => {
                let raw = args.get("value").and_then(Value::as_str).ok_or("set headers requires JSON object")?;
                let headers: Value = serde_json::from_str(raw).map_err(|e| format!("invalid headers JSON: {e}"))?;
                self.cdp
                    .send("Network.setExtraHTTPHeaders", json!({ "headers": headers }), Some(&sid))
                    .await?;
                Ok(CommandResponse::ok(id, "Extra HTTP headers set", json!({ "headers": headers })))
            }
            "offline" => {
                let on = args.get("value").and_then(Value::as_str).unwrap_or("on") != "off";
                self.cdp
                    .send(
                        "Network.emulateNetworkConditions",
                        json!({ "offline": on, "latency": 0, "downloadThroughput": -1, "uploadThroughput": -1 }),
                        Some(&sid),
                    )
                    .await?;
                Ok(CommandResponse::ok(id, format!("Offline mode: {on}"), json!({ "offline": on })))
            }
            other => Err(format!("unknown set subcommand '{other}'")),
        }
    }

    async fn cmd_console(&mut self, id: u64, args: &Value) -> Result<CommandResponse, String> {
        let _ = self.sync_live_state().await;
        let clear = args.get("clear").and_then(Value::as_bool).unwrap_or(false);
        let tab = self.tabs.get_mut(self.active_tab).ok_or("no active tab")?;
        let items: Vec<ConsoleItem> = if clear {
            tab.console.drain(..).collect()
        } else {
            tab.console.iter().cloned().collect()
        };
        let mut text = String::with_capacity(items.len() * 32);
        for (i, c) in items.iter().enumerate() {
            if i > 0 {
                text.push('\n');
            }
            let _ = write!(text, "[{}] {}", c.level, c.text);
        }
        Ok(CommandResponse::ok_untrusted(id, text, json!({ "messages": items })))
    }

    async fn cmd_errors(&mut self, id: u64, args: &Value) -> Result<CommandResponse, String> {
        let _ = self.sync_live_state().await;
        let clear = args.get("clear").and_then(Value::as_bool).unwrap_or(false);
        let tab = self.tabs.get_mut(self.active_tab).ok_or("no active tab")?;
        let items: Vec<ConsoleItem> = tab
            .console
            .iter()
            .filter(|c| c.level == "error")
            .cloned()
            .collect();
        if clear {
            tab.console.retain(|c| c.level != "error");
        }
        let mut text = String::with_capacity(items.len() * 32);
        for (i, c) in items.iter().enumerate() {
            if i > 0 {
                text.push('\n');
            }
            text.push_str(&c.text);
        }
        Ok(CommandResponse::ok_untrusted(id, text, json!({ "errors": items })))
    }

    async fn cmd_network(&mut self, id: u64, args: &Value) -> Result<CommandResponse, String> {
        let _ = self.sync_live_state().await;
        let sub = args.get("sub").and_then(Value::as_str).unwrap_or("requests");
        match sub {
            "requests" => {
                let clear = args.get("clear").and_then(Value::as_bool).unwrap_or(false);
                let tab = self.tabs.get_mut(self.active_tab).ok_or("no active tab")?;
                let items: Vec<NetworkItem> = if clear {
                    tab.network.drain(..).collect()
                } else {
                    tab.network.iter().cloned().collect()
                };
                let mut text = String::with_capacity(items.len() * 64);
                for (i, n) in items.iter().enumerate() {
                    if i > 0 {
                        text.push('\n');
                    }
                    text.push_str(&n.method);
                    text.push(' ');
                    text.push_str(&n.url);
                    text.push_str(" [");
                    if let Some(s) = n.status {
                        let _ = write!(text, "{s}");
                    } else if let Some(ref f) = n.failure {
                        text.push_str(f);
                    } else {
                        text.push_str("pending");
                    }
                    text.push_str("] ");
                    text.push_str(&n.resource_type);
                }
                Ok(CommandResponse::ok_untrusted(id, text, json!({ "requests": items })))
            }
            "route" => {
                self.guard.caps.require("network", "network route")?;
                let url = args.get("url").and_then(Value::as_str).ok_or("network route requires a URL pattern")?;
                let sid = self.current_sid()?;
                let mut mock = json!({ "url": url });
                if args.get("abort").and_then(Value::as_bool) == Some(true) {
                    mock["abort"] = Value::Bool(true);
                } else {
                    if let Some(status) = args.get("status").and_then(Value::as_u64) {
                        mock["status"] = json!(status);
                    }
                    if let Some(body) = args.get("body").and_then(Value::as_str) {
                        if args.get("jsonBody").and_then(Value::as_bool) == Some(true) {
                            let parsed: Value = serde_json::from_str(body)
                                .map_err(|e| format!("invalid JSON body: {e}"))?;
                            mock["json"] = parsed;
                        } else {
                            mock["body"] = Value::String(body.to_string());
                        }
                    }
                }
                self.cdp
                    .send("Pyro.run", json!({ "steps": [{ "mock": mock }] }), Some(&sid))
                    .await?;
                Ok(CommandResponse::ok(
                    id,
                    format!("Routed {url}"),
                    json!({ "url": url }),
                ))
            }
            "unroute" => {
                self.guard.caps.require("network", "network unroute")?;
                let sid = self.current_sid()?;
                let mut unmock = json!({});
                if let Some(url) = args.get("url").and_then(Value::as_str) {
                    unmock["url"] = Value::String(url.to_string());
                }
                self.cdp
                    .send("Pyro.run", json!({ "steps": [{ "unmock": unmock }] }), Some(&sid))
                    .await?;
                Ok(CommandResponse::ok(id, "Route removed", json!({ "unrouted": true })))
            }
            other => Err(format!("unknown network subcommand '{other}' (expected requests|route|unroute)")),
        }
    }

    async fn cmd_cookies(&mut self, id: u64, args: &Value) -> Result<CommandResponse, String> {
        self.guard.caps.require("core", "cookies")?;
        let sub = args.get("sub").and_then(Value::as_str).unwrap_or("get");
        let sid = self.current_sid()?;
        match sub {
            "get" => {
                let res = self.cdp.send("Network.getCookies", json!({}), Some(&sid)).await?;
                let cookies = res.get("cookies").cloned().unwrap_or_else(|| json!([]));
                let text = serde_json::to_string_pretty(&cookies).unwrap_or_default();
                Ok(CommandResponse::ok_untrusted(id, text, json!({ "cookies": cookies })))
            }
            "set" => {
                let name = args.get("name").and_then(Value::as_str).ok_or("cookies set requires name")?;
                let value = args.get("value").and_then(Value::as_str).ok_or("cookies set requires value")?;
                let url = args
                    .get("url")
                    .and_then(Value::as_str)
                    .map(String::from)
                    .unwrap_or_else(|| self.active_url());
                self.cdp
                    .send(
                        "Network.setCookie",
                        json!({ "name": name, "value": value, "url": url }),
                        Some(&sid),
                    )
                    .await?;
                Ok(CommandResponse::ok(id, format!("Set cookie {name}"), json!({ "name": name })))
            }
            "clear" => {
                self.cdp.send("Network.clearBrowserCookies", json!({}), Some(&sid)).await?;
                Ok(CommandResponse::ok(id, "Cleared cookies", json!({ "cleared": true })))
            }
            other => Err(format!("unknown cookies subcommand '{other}'")),
        }
    }

    async fn cmd_storage(&mut self, id: u64, args: &Value) -> Result<CommandResponse, String> {
        self.guard.caps.require("core", "storage")?;
        let kind = args.get("kind").and_then(Value::as_str).unwrap_or("local");
        let store = match kind {
            "local" => "localStorage",
            "session" => "sessionStorage",
            other => return Err(format!("storage kind must be local|session, got '{other}'")),
        };
        let sub = args.get("sub").and_then(Value::as_str).unwrap_or("get");
        let sid = self.current_sid()?;
        let expr = match sub {
            "get" => {
                if let Some(k) = args.get("key").and_then(Value::as_str) {
                    let k_json = serde_json::to_string(k).unwrap();
                    format!("{store}.getItem({k_json})")
                } else {
                    format!("Object.fromEntries(Object.entries({store}))")
                }
            }
            "set" => {
                let k = args.get("key").and_then(Value::as_str).ok_or("storage set requires key")?;
                let v = args.get("value").and_then(Value::as_str).ok_or("storage set requires value")?;
                let k_json = serde_json::to_string(k).unwrap();
                let v_json = serde_json::to_string(v).unwrap();
                format!("({store}.setItem({k_json}, {v_json}), true)")
            }
            "clear" => format!("({store}.clear(), true)"),
            other => return Err(format!("unknown storage subcommand '{other}'")),
        };
        let res = self
            .cdp
            .send(
                "Pyro.run",
                json!({ "steps": [{ "eval": { "expression": expr, "as": "v", "timeout": self.action_timeout_ms } }] }),
                Some(&sid),
            )
            .await?;
        let val = res.pointer("/reads/v").cloned().unwrap_or(Value::Null);
        let text = match &val {
            Value::String(s) => s.clone(),
            other => serde_json::to_string_pretty(other).unwrap_or_default(),
        };
        Ok(CommandResponse::ok_untrusted(id, text, json!({ "storage": val })))
    }

    async fn capture_storage_state(&mut self) -> Result<StorageState, String> {
        let sid = self.current_sid()?;
        let (cookies_res, ls_res) = tokio::join!(
            self.cdp.send("Network.getCookies", json!({}), Some(&sid)),
            self.cdp.send(
                "Pyro.run",
                json!({
                    "steps": [{
                        "eval": {
                            "expression": "({ origin: location.origin, items: Object.entries(localStorage).map(([name, value]) => ({ name, value })) })",
                            "as": "ls",
                            "timeout": 2000
                        }
                    }]
                }),
                Some(&sid),
            ),
        );
        let cookies = cookies_res
            .ok()
            .and_then(|v| v.get("cookies").and_then(Value::as_array).cloned())
            .unwrap_or_default();

        let mut origins = Vec::new();
        if let Ok(res) = ls_res {
            if let Some(ls) = res.pointer("/reads/ls") {
                if let Some(origin) = ls.get("origin").and_then(Value::as_str) {
                    if origin != "null" && !origin.is_empty() {
                        let entries: Vec<StorageEntry> = ls
                            .get("items")
                            .and_then(|i| serde_json::from_value(i.clone()).ok())
                            .unwrap_or_default();
                        origins.push(OriginStorage {
                            origin: origin.to_string(),
                            local_storage: entries,
                        });
                    }
                }
            }
        }
        Ok(StorageState { cookies, origins, login: None })
    }

    async fn apply_storage_state(&mut self, state: &StorageState) -> Result<(), String> {
        let sid = self.current_sid()?;
        let ls_steps: Vec<Value> = state
            .origins
            .iter()
            .filter(|orig| !orig.local_storage.is_empty())
            .map(|orig| {
                let items_json =
                    serde_json::to_string(&orig.local_storage).unwrap_or_else(|_| "[]".into());
                let origin_json = serde_json::to_string(&orig.origin).unwrap();
                json!({
                    "eval": {
                        "expression": format!(
                            "if (location.origin === {origin_json}) {{ for (const e of {items_json}) localStorage.setItem(e.name, e.value); }}"
                        ),
                        "timeout": 2000
                    }
                })
            })
            .collect();

        let (_, _) = tokio::join!(
            async {
                if !state.cookies.is_empty() {
                    let _ = self
                        .cdp
                        .send("Network.setCookies", json!({ "cookies": state.cookies }), Some(&sid))
                        .await;
                }
            },
            async {
                if !ls_steps.is_empty() {
                    let _ = self
                        .cdp
                        .send("Pyro.run", json!({ "steps": ls_steps }), Some(&sid))
                        .await;
                }
            },
        );
        Ok(())
    }

    async fn cmd_state(&mut self, id: u64, args: &Value, cwd: Option<&Path>) -> Result<CommandResponse, String> {
        self.guard.caps.require("files", "state")?;
        let sub = args.get("sub").and_then(Value::as_str).ok_or("state requires save|load")?;
        let file = args.get("file").and_then(Value::as_str).ok_or("state requires a file path")?;
        match sub {
            "save" => {
                let out = self.guard.resolve_output_path(file, cwd)?;
                let st = self.capture_storage_state().await?;
                save_state_file(&out, &st)?;
                Ok(CommandResponse::ok(
                    id,
                    format!("Saved state ({} cookies, {} origins) to {}", st.cookies.len(), st.origins.len(), out.display()),
                    json!({ "path": out.to_string_lossy(), "cookies": st.cookies.len(), "origins": st.origins.len() }),
                ))
            }
            "load" => {
                let p = self.guard.resolve_upload_path(file, cwd)?;
                let st = load_state_file(&p)?;
                self.apply_storage_state(&st).await?;
                Ok(CommandResponse::ok(
                    id,
                    format!("Loaded state ({} cookies, {} origins) from {}", st.cookies.len(), st.origins.len(), p.display()),
                    json!({ "path": p.to_string_lossy(), "cookies": st.cookies.len(), "origins": st.origins.len() }),
                ))
            }
            other => Err(format!("unknown state subcommand '{other}' (expected save|load)")),
        }
    }

    async fn cmd_profile(&mut self, id: u64, args: &Value) -> Result<CommandResponse, String> {
        let sub = args.get("sub").and_then(Value::as_str).unwrap_or("list");
        match sub {
            "list" => {
                let names = list_profiles(&self.profile_dir)?;
                let text = if names.is_empty() {
                    "(no stored profiles)".to_string()
                } else {
                    names.join("\n")
                };
                Ok(CommandResponse::ok(id, text, json!({ "profiles": names })))
            }
            "load" => {
                let name = args.get("name").and_then(Value::as_str).ok_or("profile load requires a name")?;
                let (state, identity) = load_profile(&self.profile_dir, name)?;
                if let Some(id_cfg) = identity {
                    if let Some(vp) = id_cfg.viewport {
                        self.viewport = (vp.width, vp.height);
                    }
                    if let Some(scale) = id_cfg.device_scale_factor {
                        self.dpr = scale;
                    }
                    if let Some(ua) = id_cfg.user_agent {
                        self.user_agent = Some(ua);
                    }
                    self.apply_tab_emulation(self.active_tab).await?;
                }
                self.apply_storage_state(&state).await?;
                Ok(CommandResponse::ok(
                    id,
                    format!("Loaded profile '{name}' ({} cookies)", state.cookies.len()),
                    json!({ "profile": name, "cookies": state.cookies.len() }),
                ))
            }
            "save" => {
                self.guard.caps.require("profiles", "profile save")?;
                let name = args.get("name").and_then(Value::as_str).ok_or("profile save requires a name")?;
                let state = self.capture_storage_state().await?;
                let path = save_profile(&self.profile_dir, name, &state)?;
                Ok(CommandResponse::ok(
                    id,
                    format!("Saved profile '{name}' to {}", path.display()),
                    json!({ "profile": name, "path": path.to_string_lossy() }),
                ))
            }
            "delete" => {
                self.guard.caps.require("profiles", "profile delete")?;
                let name = args.get("name").and_then(Value::as_str).ok_or("profile delete requires a name")?;
                let all = args.get("all").and_then(Value::as_bool).unwrap_or(false);
                delete_profile(&self.profile_dir, name, all)?;
                Ok(CommandResponse::ok(
                    id,
                    format!("Deleted profile '{name}'"),
                    json!({ "deleted": name }),
                ))
            }
            other => Err(format!("unknown profile subcommand '{other}' (expected list|load|save|delete)")),
        }
    }
}

fn handle_cdp_event(
    ev: CdpEvent,
    live: &Arc<Mutex<LiveEvents>>,
    cdp: &CdpClient,
    origins: &crate::security::OriginPolicy,
) {
    match ev.method.as_str() {
        "Runtime.consoleAPICalled" => {
            if let Some(sid) = ev.session_id {
                let level = ev.params.get("type").and_then(Value::as_str).unwrap_or("log").to_string();
                let text = ev
                    .params
                    .get("args")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .map(|a| {
                                a.get("value")
                                    .map(|v| match v {
                                        Value::String(s) => s.clone(),
                                        other => other.to_string(),
                                    })
                                    .or_else(|| a.get("description").and_then(Value::as_str).map(String::from))
                                    .unwrap_or_default()
                            })
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                    .unwrap_or_default();
                let mut l = live.lock().unwrap();
                let q = l.console_by_session.entry(sid).or_default();
                if q.len() >= CONSOLE_LIMIT {
                    q.pop_front();
                }
                q.push_back(ConsoleItem { level, text });
            }
        }
        "Runtime.exceptionThrown" => {
            if let Some(sid) = ev.session_id {
                let text = ev
                    .params
                    .pointer("/exceptionDetails/exception/description")
                    .or_else(|| ev.params.pointer("/exceptionDetails/text"))
                    .and_then(Value::as_str)
                    .unwrap_or("Uncaught exception")
                    .to_string();
                let mut l = live.lock().unwrap();
                let q = l.console_by_session.entry(sid).or_default();
                if q.len() >= CONSOLE_LIMIT {
                    q.pop_front();
                }
                q.push_back(ConsoleItem { level: "error".into(), text });
            }
        }
        "Network.requestWillBeSent" => {
            if let Some(sid) = ev.session_id {
                let req_id = ev.params.get("requestId").and_then(Value::as_str).unwrap_or("").to_string();
                let method = ev.params.pointer("/request/method").and_then(Value::as_str).unwrap_or("GET").to_string();
                let url = ev.params.pointer("/request/url").and_then(Value::as_str).unwrap_or("").to_string();
                let rtype = ev.params.get("type").and_then(Value::as_str).unwrap_or("Other").to_string();
                let mut l = live.lock().unwrap();
                let q = l.network_by_session.entry(sid).or_default();
                q.push(NetworkItem {
                    request_id: req_id,
                    method,
                    url,
                    resource_type: rtype,
                    status: None,
                    failure: None,
                });
            }
        }
        "Network.responseReceived" => {
            if let Some(sid) = ev.session_id {
                let req_id = ev.params.get("requestId").and_then(Value::as_str).unwrap_or("");
                let status = ev.params.pointer("/response/status").and_then(Value::as_u64);
                let mut l = live.lock().unwrap();
                if let Some(q) = l.network_by_session.get_mut(&sid) {
                    if let Some(item) = q.get_mut_by_id(req_id) {
                        item.status = status;
                    }
                }
            }
        }
        "Network.loadingFailed" => {
            if let Some(sid) = ev.session_id {
                let req_id = ev.params.get("requestId").and_then(Value::as_str).unwrap_or("");
                let err = ev.params.get("errorText").and_then(Value::as_str).map(String::from);
                let mut l = live.lock().unwrap();
                if let Some(q) = l.network_by_session.get_mut(&sid) {
                    if let Some(item) = q.get_mut_by_id(req_id) {
                        item.failure = err;
                    }
                }
            }
        }
        "Page.javascriptDialogOpening" => {
            if let Some(sid) = ev.session_id {
                let dlg = DialogState {
                    dialog_type: ev.params.get("type").and_then(Value::as_str).unwrap_or("alert").to_string(),
                    message: ev.params.get("message").and_then(Value::as_str).unwrap_or("").to_string(),
                    default_prompt: ev.params.get("defaultPrompt").and_then(Value::as_str).map(String::from),
                };
                let mut l = live.lock().unwrap();
                l.dialog_by_session.insert(sid, Some(dlg));
            }
        }
        "Page.javascriptDialogClosed" => {
            if let Some(sid) = ev.session_id {
                let mut l = live.lock().unwrap();
                l.dialog_by_session.insert(sid, None);
            }
        }
        "Target.targetCreated" => {
            if let Some(info) = ev.params.get("targetInfo") {
                if info.get("type").and_then(Value::as_str) == Some("page") {
                    if let Some(tid) = info.get("targetId").and_then(Value::as_str) {
                        let url = info.get("url").and_then(Value::as_str).unwrap_or("about:blank").to_string();
                        let mut l = live.lock().unwrap();
                        l.new_targets.push((tid.to_string(), url));
                    }
                }
            }
        }
        "Fetch.requestPaused" => {
            if let Some(sid) = ev.session_id {
                let req_id = ev.params.get("requestId").and_then(Value::as_str).unwrap_or("");
                let url = ev.params.pointer("/request/url").and_then(Value::as_str).unwrap_or("");
                if origins.check(url).is_err() {
                    {
                        let mut l = live.lock().unwrap();
                        l.pending_events.push(format!("Blocked request by origin policy: {url}"));
                    }
                    let _ = cdp.send_no_reply(
                        "Fetch.failRequest",
                        json!({ "requestId": req_id, "errorReason": "BlockedByClient" }),
                        Some(&sid),
                    );
                } else {
                    let _ = cdp.send_no_reply(
                        "Fetch.continueRequest",
                        json!({ "requestId": req_id }),
                        Some(&sid),
                    );
                }
            }
        }
        _ => {}
    }
}

fn parse_ref_token(target: &str) -> Option<&str> {
    let s = target.strip_prefix('@').unwrap_or(target);
    let bytes = s.as_bytes();
    // Matches `e12` or `f1e12`
    if let Some(rest) = s.strip_prefix('e') {
        if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
            return Some(s);
        }
    }
    if bytes.first() == Some(&b'f') {
        if let Some(e_pos) = s[1..].find('e') {
            let f_num = &s[1..1 + e_pos];
            let e_num = &s[2 + e_pos..];
            if !f_num.is_empty()
                && !e_num.is_empty()
                && f_num.bytes().all(|b| b.is_ascii_digit())
                && e_num.bytes().all(|b| b.is_ascii_digit())
            {
                return Some(s);
            }
        }
    }
    None
}

fn normalize_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.contains("://")
        || trimmed.starts_with("about:")
        || trimmed.starts_with("data:")
        || trimmed.starts_with("javascript:")
        || trimmed.starts_with("file:")
    {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    }
}

fn format_action_error(target: &str, err: &str) -> String {
    if parse_ref_token(target).is_some() && (err.contains("matched no element") || err.contains("timed out")) {
        format!("{err}\nHint: ref '{target}' may be stale after a page update — run `pyro snapshot -i` to refresh refs.")
    } else {
        err.to_string()
    }
}

fn glob_to_regex(glob: &str) -> String {
    let mut out = String::from("^");
    let chars: Vec<char> = glob.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '*' && chars.get(i + 1) == Some(&'*') {
            out.push_str(".*");
            i += 2;
        } else if chars[i] == '*' {
            out.push_str("[^/]*");
            i += 1;
        } else if chars[i] == '?' {
            out.push('.');
            i += 1;
        } else {
            if "\\.+^$()|[]{}".contains(chars[i]) {
                out.push('\\');
            }
            out.push(chars[i]);
            i += 1;
        }
    }
    out.push('$');
    out
}
