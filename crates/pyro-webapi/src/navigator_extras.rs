//! `navigator.userAgentData`, `navigator.permissions`, `navigator.clipboard`,
//! `navigator.geolocation`, `ClipboardItem` and `Notification`. Their classes are made in JS (navigator_extras.js) on
//! a realm's first use of any of them, so realms that never touch them pay
//! nothing. Permissions and the clipboard belong to the browser context
//! ([`ContextServices`], shared by its pages); client hints come from the
//! page's user agent override.
use std::cell::{Cell, RefCell};
use std::fmt::Write as _;
use std::rc::Rc;
use std::sync::{Arc, RwLock};

use pyro_js::{JsError, JsResult, Persistent, Scope, Value};
use rustc_hash::FxHashMap;

use crate::page::PageDom;

/// `Emulation.setUserAgentOverride`'s `userAgentMetadata` (client hints).
/// Optional fields left out (`None`) take the browser's own values, as
/// Chrome fills them in (Playwright's `userAgent` option sends no brands).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UserAgentMetadata {
    /// (brand, version) pairs.
    pub brands: Option<Vec<(String, String)>>,
    pub full_version_list: Option<Vec<(String, String)>>,
    pub full_version: Option<String>,
    pub platform: String,
    pub platform_version: String,
    pub architecture: String,
    pub model: String,
    pub mobile: bool,
    pub bitness: Option<String>,
    pub wow64: bool,
    pub form_factors: Option<Vec<String>>,
}

/// Chromium's brand list for a major version
/// (`embedder_support::GenerateBrandVersionList`): a GREASE brand whose name,
/// version and position derive from the major version, then Chromium and
/// Google Chrome. Measured: Chrome 156 reports
/// `"Not:A-Brand";v="8", "Chromium";v="156", "Google Chrome";v="156"`.
fn brand_list(seed: usize, version: &str, full: bool) -> Vec<(String, String)> {
    const CHARS: [char; 11] = [' ', '(', ':', '-', '.', '/', ')', ';', '=', '?', '_'];
    const VERSIONS: [&str; 3] = ["8", "99", "24"];
    const ORDERS: [[usize; 3]; 6] = [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]];
    let name = format!("Not{}A{}Brand", CHARS[seed % CHARS.len()], CHARS[(seed + 1) % CHARS.len()]);
    let grease = VERSIONS[seed % VERSIONS.len()];
    let grease = if full { format!("{grease}.0.0.0") } else { grease.to_owned() };
    let order = ORDERS[seed % ORDERS.len()];
    let mut list = vec![Default::default(); 3];
    list[order[0]] = (name, grease);
    list[order[1]] = ("Chromium".to_owned(), version.to_owned());
    list[order[2]] = ("Google Chrome".to_owned(), version.to_owned());
    list
}

impl UserAgentMetadata {
    /// The browser's own hints for its user agent string: Chrome's brands
    /// when it names a Chrome version, none otherwise (pyro's
    /// default agent names none).
    pub fn from_user_agent(ua: &str, platform: &str) -> UserAgentMetadata {
        let full = ua
            .split_whitespace()
            .find_map(|t| t.strip_prefix("Chrome/").or_else(|| t.strip_prefix("HeadlessChrome/")))
            .unwrap_or("");
        let major = full.split('.').next().unwrap_or("");
        let seed = major.parse::<usize>().ok();
        let mobile = ua.contains("Mobile");
        let platform = match platform {
            p if p.starts_with("Mac") => "macOS",
            p if p.starts_with("Win") => "Windows",
            p if p.starts_with("Linux") && ua.contains("Android") => "Android",
            p if p.starts_with("Linux") => "Linux",
            p if p.starts_with("iP") => "iOS",
            _ => "",
        };
        UserAgentMetadata {
            brands: Some(seed.map(|s| brand_list(s, major, false)).unwrap_or_default()),
            full_version_list: Some(seed.map(|s| brand_list(s, full, true)).unwrap_or_default()),
            full_version: Some(full.into()),
            platform: platform.into(),
            platform_version: String::new(),
            architecture: if cfg!(target_arch = "aarch64") { "arm".into() } else { "x86".into() },
            model: String::new(),
            mobile,
            bitness: Some("64".into()),
            wow64: false,
            form_factors: Some(vec![if mobile { "Mobile".into() } else { "Desktop".into() }]),
        }
    }

    /// Chrome's hints for a user agent overridden without metadata: all
    /// empty, so pages do not take the agent for Chrome's.
    pub fn empty() -> UserAgentMetadata {
        UserAgentMetadata {
            brands: Some(Vec::new()),
            full_version_list: Some(Vec::new()),
            full_version: Some(String::new()),
            bitness: Some(String::new()),
            form_factors: Some(Vec::new()),
            ..Default::default()
        }
    }

    /// The JSON navigator_extras.js reads; `defaults` fills the fields the
    /// metadata left out.
    fn json(&self, defaults: impl FnOnce() -> UserAgentMetadata) -> String {
        let complete = self.brands.is_some()
            && self.full_version_list.is_some()
            && self.full_version.is_some()
            && self.bitness.is_some()
            && self.form_factors.is_some();
        let defaults = if complete { None } else { Some(defaults()) };
        let list = |own: &Option<Vec<(String, String)>>,
                    of: fn(&UserAgentMetadata) -> &Option<Vec<(String, String)>>| {
            own.clone().or_else(|| defaults.as_ref().and_then(|d| of(d).clone())).unwrap_or_default()
        };
        let brand_list = list(&self.brands, |d| &d.brands);
        let full_version_list = list(&self.full_version_list, |d| &d.full_version_list);
        let pick = |own: &Option<String>, of: fn(&UserAgentMetadata) -> &Option<String>| {
            own.clone().or_else(|| defaults.as_ref().and_then(|d| of(d).clone())).unwrap_or_default()
        };
        let full_version = pick(&self.full_version, |d| &d.full_version);
        let bitness = pick(&self.bitness, |d| &d.bitness);
        let form_factors = self
            .form_factors
            .clone()
            .or_else(|| defaults.as_ref().and_then(|d| d.form_factors.clone()))
            .unwrap_or_default();
        let mut out = String::from("{");
        let brands = |out: &mut String, key: &str, list: &[(String, String)]| {
            let _ = write!(out, "\"{key}\":[");
            for (i, (brand, version)) in list.iter().enumerate() {
                let sep = if i == 0 { "" } else { "," };
                let _ = write!(out, "{sep}{{\"brand\":{},\"version\":{}}}", quote(brand), quote(version));
            }
            out.push_str("],");
        };
        brands(&mut out, "brands", &brand_list);
        brands(&mut out, "fullVersionList", &full_version_list);
        let factors: Vec<String> = form_factors.iter().map(|f| quote(f)).collect();
        let _ = write!(
            out,
            "\"mobile\":{},\"platform\":{},\"platformVersion\":{},\"architecture\":{},\"model\":{},\"bitness\":{},\"wow64\":{},\"uaFullVersion\":{},\"formFactors\":[{}]}}",
            self.mobile,
            quote(&self.platform),
            quote(&self.platform_version),
            quote(&self.architecture),
            quote(&self.model),
            quote(&bitness),
            self.wow64,
            quote(&full_version),
            factors.join(",")
        );
        out
    }
}

/// A JSON string literal.
pub(crate) fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PermissionSetting {
    Granted,
    Denied,
    Prompt,
}

impl PermissionSetting {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Granted => "granted",
            Self::Denied => "denied",
            Self::Prompt => "prompt",
        }
    }
}

/// The settings of one origin (or of every origin, keyed `None`).
#[derive(Default)]
struct OriginPermissions {
    settings: FxHashMap<String, PermissionSetting>,
    /// `Browser.grantPermissions` denies what it does not list.
    deny_others: bool,
}

/// One clipboard entry: MIME type, data, and whether the data is bytes
/// (each `char` one byte) rather than text.
type ClipboardEntry = (String, String, bool);

/// Permissions follow a browser context across its owner and worker threads.
///
/// The table also holds the context's storage access rules (WebDriver "Set Storage Access"):
/// they follow the context the same way, and `Browser.resetPermissions` leaves them alone.
#[derive(Clone, Default)]
pub(crate) struct PermissionTable(
    Arc<RwLock<FxHashMap<Option<String>, OriginPermissions>>>,
    Arc<RwLock<Arc<Vec<pyro_net::cookies::CookieAccessRule>>>>,
    /// Whether the storage access rules are not empty: every request asks it, and a context without rules
    /// (the default) answers with this load alone, not the lock and the `Arc` clone of the list.
    Arc<std::sync::atomic::AtomicBool>,
);

/// State a browser context's pages share: its permission table and its
/// clipboard (in memory; nothing reaches the system clipboard).
#[derive(Default)]
pub struct ContextServices {
    pub(crate) permissions: PermissionTable,
    pub(crate) web_locks: crate::web_locks::LockService,
    /// The context's Compute Pressure sources (`crate::pressure`).
    pressure: crate::pressure::PressureHub,
    clipboard: RefCell<Vec<ClipboardEntry>>,
    /// Counts the clipboard's changes: a `ClipboardItem` read earlier is stale once it moved on.
    clipboard_generation: Cell<u64>,
    /// Sequence counter and active async write cancellation callback (per browser context).
    clipboard_write_seq: Cell<u64>,
    clipboard_pending: RefCell<Option<(u64, std::rc::Weak<PageDom>, pyro_js::WeakRealm, pyro_js::Persistent)>>,
    /// Documents that have accessed `navigator.clipboard` (for `clipboardchange` notifications).
    clipboard_pages: RefCell<Vec<std::rc::Weak<PageDom>>>,
    /// Documents with PermissionStatus change listeners.
    watchers: RefCell<Vec<std::rc::Weak<PageDom>>>,
    /// `Emulation.setGeolocationOverride`. Outer `None`: no override.
    geolocation: RefCell<Option<Option<GeolocationFix>>>,
    /// Service worker registrations and clients (`crate::service_worker`).
    pub(crate) service_workers: crate::service_worker::Registry,
    /// The `Report-To` groups the context's responses delivered, by origin
    /// (`crate::reporting_store`).
    pub(crate) report_to: RefCell<crate::reporting_store::ReportToStore>,
    /// The virtual sensors (`crate::sensors`).
    pub(crate) sensors: RefCell<crate::sensors::SensorHub>,
    /// The WebUSB Testing API's fake devices (`crate::usb`), shared with the context's workers.
    pub(crate) usb: crate::usb::UsbHub,
    /// Bounce Tracking Mitigations: the sites its top-level navigations bounced through and the ones
    /// the user activated (`crate::bounce_tracking`).
    pub(crate) bounce: RefCell<crate::bounce_tracking::BounceTracker>,
    /// File API "blob URL store": the context's object URLs, shared by its documents and workers.
    pub(crate) blob_urls: crate::url::BlobUrlStore,
    /// Typed per-context extension state for decoupled WebAPI subsystems.
    extensions: crate::extensions::ExtensionMap,
}

/// A position `navigator.geolocation` reports. CDP's optional coordinates are
/// `None` when the override leaves them out.
#[derive(Clone, Debug, PartialEq)]
pub struct GeolocationFix {
    pub latitude: f64,
    pub longitude: f64,
    pub accuracy: f64,
    pub altitude: Option<f64>,
    pub altitude_accuracy: Option<f64>,
    pub heading: Option<f64>,
    pub speed: Option<f64>,
}

impl ContextServices {
    pub(crate) fn for_worker(
        permissions: PermissionTable,
        web_locks: crate::web_locks::LockService,
        pressure: crate::pressure::PressureHub,
        blob_urls: crate::url::BlobUrlStore,
        usb: crate::usb::UsbHub,
    ) -> Self {
        Self { permissions, web_locks, pressure, blob_urls, usb, ..Self::default() }
    }

    /// The context's pressure sources: what `PressureObserver` reads and `Emulation.setPressure*Override` drives.
    pub fn pressure(&self) -> &crate::pressure::PressureHub {
        &self.pressure
    }

    /// Returns per-context extension state of type `T`, inserting `T::default()` if absent.
    pub fn ext<T: 'static + Default>(&self) -> Rc<T> {
        self.extensions.get_or_default::<T>()
    }

    /// Returns per-context extension state of type `T`, computing `init()` if absent.
    pub fn ext_with<T: 'static>(&self, init: impl FnOnce() -> T) -> Rc<T> {
        self.extensions.get_or_init(init)
    }

    /// Returns per-context extension state of type `T` if previously inserted.
    pub fn get_ext<T: 'static>(&self) -> Option<Rc<T>> {
        self.extensions.get::<T>()
    }

    /// Whether loads of this context's frames may go through a service
    /// worker (it has registrations): the one test a load pays otherwise.
    pub fn may_route_loads(&self) -> bool {
        self.service_workers.has_registrations()
    }

    /// `Browser.grantPermissions`: `names` (permission names as
    /// `navigator.permissions.query` takes them) become granted for
    /// `origin` (`None`: every origin) and the rest denied.
    pub fn grant(&self, origin: Option<String>, names: &[String]) {
        let mut table = self.permissions.0.write().unwrap_or_else(|e| e.into_inner());
        let entry = table.entry(origin).or_default();
        entry.settings = names.iter().map(|n| (n.clone(), PermissionSetting::Granted)).collect();
        entry.deny_others = true;
    }

    /// `Browser.setPermission`: one permission's setting for `origin`.
    pub fn set(&self, origin: Option<String>, name: &str, setting: PermissionSetting) {
        self.permissions.0.write().unwrap_or_else(|e| e.into_inner()).entry(origin).or_default().settings.insert(name.to_owned(), setting);
    }

    /// `Browser.setStorageAccess`: a rule blocking or allowing the unpartitioned cookies of a
    /// third-party origin under an embedding site. A later rule with the same two patterns
    /// replaces the earlier; of the rest the latest that matches decides. A list that blocks
    /// nothing is dropped, so a context whose rules were all lifted is as free as one without.
    pub fn set_cookie_access(&self, rule: pyro_net::cookies::CookieAccessRule) {
        let mut rules = self.permissions.1.write().unwrap_or_else(|e| e.into_inner());
        let mut next: Vec<_> = rules.iter().filter(|r| !r.same_patterns(&rule)).cloned().collect();
        next.push(rule);
        if next.iter().all(|r| !r.blocked) {
            next.clear();
        }
        // (Under the write lock: a reader of the flag then finds the list it announces.)
        self.permissions.2.store(!next.is_empty(), std::sync::atomic::Ordering::Release);
        *rules = Arc::new(next);
    }

    /// Whether the context has any storage access rule: false for a context without one, by one atomic load.
    pub(crate) fn has_cookie_access_rules(&self) -> bool {
        self.permissions.2.load(std::sync::atomic::Ordering::Acquire)
    }

    /// The context's storage access rules (empty: no document is a third party for cookies).
    pub(crate) fn cookie_access_rules(&self) -> Arc<Vec<pyro_net::cookies::CookieAccessRule>> {
        self.permissions.1.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The `storage-access` permission of a document of origin `own` embedded under `top`. The
    /// setting is made for the top-level origin (testdriver's `set_permission` is the top-level
    /// context's) or for the embedded one (a window of that origin, as top-level, set it): the
    /// document's own entry decides first, then the embedding's, then the every-origin one.
    pub(crate) fn storage_access_state(&self, own: Option<&str>, top: Option<&str>) -> PermissionSetting {
        let table = self.permissions.0.read().unwrap_or_else(|e| e.into_inner());
        let keys = [top.map(|t| Some(t.to_owned())), own.map(|o| Some(o.to_owned())), Some(None)];
        for entry in keys.iter().flatten().filter_map(|k| table.get(k)) {
            if let Some(setting) = entry.settings.get("storage-access") {
                return *setting;
            }
            if entry.deny_others {
                return PermissionSetting::Denied;
            }
        }
        PermissionSetting::Prompt
    }

    /// `Browser.resetPermissions`.
    pub fn reset(&self) {
        self.permissions.0.write().unwrap_or_else(|e| e.into_inner()).clear();
    }

    /// The state `navigator.permissions.query({name})` reports in a document
    /// of `origin` (`None`: an opaque origin).
    pub fn state(&self, origin: Option<&str>, name: &str) -> PermissionSetting {
        let table = self.permissions.0.read().unwrap_or_else(|e| e.into_inner());
        // The origin's own entry first, then the every-origin one.
        let own = origin.and_then(|o| table.get(&Some(o.to_owned())));
        for entry in own.into_iter().chain(table.get(&None)) {
            if let Some(setting) = entry.settings.get(name) {
                return *setting;
            }
            if entry.deny_others {
                return PermissionSetting::Denied;
            }
        }
        // Chrome grants writing to the clipboard of a focused page.
        if name == "clipboard-write" {
            PermissionSetting::Granted
        } else {
            PermissionSetting::Prompt
        }
    }

    /// After a permission change: each document with PermissionStatus
    /// change listeners re-reads their states in one task, firing `change`
    /// on those that flipped. Documents without listeners cost nothing.
    pub fn notify_changed(&self) {
        let mut watchers = self.watchers.borrow_mut();
        watchers.retain(|w| w.upgrade().is_some_and(|p| !p.is_disposed()));
        let pages: Vec<Rc<PageDom>> = watchers.iter().filter_map(std::rc::Weak::upgrade).collect();
        drop(watchers);
        for page in pages {
            let weak = Rc::downgrade(&page);
            page.post_task(Box::new(move || {
                let Some(page) = weak.upgrade() else { return };
                let watchers: Vec<_> = page.permission_watchers.borrow().clone();
                for (realm, refresh) in watchers {
                    let Some(realm) = realm.upgrade() else { continue };
                    let Ok(s) = realm.scope() else { continue };
                    if let Some(f) = refresh.get(&s).as_object() {
                        if let Err(e) = f.call(None, &[]) {
                            s.report_exception(&e);
                        }
                    }
                }
                // Permission elements (`:granted`) follow the new settings.
                crate::permission_element::permissions_changed(&page);
            }));
        }
    }

    /// Registers `page` to be told when a permission changes (a document with PermissionStatus
    /// listeners, or with a permission element).
    pub(crate) fn watch(&self, page: &Rc<PageDom>) {
        let mut watchers = self.watchers.borrow_mut();
        if !watchers.iter().any(|w| std::ptr::eq(w.as_ptr(), Rc::as_ptr(page))) {
            watchers.push(Rc::downgrade(page));
        }
    }

    /// `Emulation.setGeolocationOverride`: `Some(None)` makes the position
    /// unavailable, `None` clears the override.
    pub fn set_geolocation(&self, fix: Option<Option<GeolocationFix>>) {
        *self.geolocation.borrow_mut() = fix;
    }

    /// The clipboard's `text/plain` entry (CDP-side inspection and tests).
    pub fn clipboard_text(&self) -> Option<String> {
        self.clipboard.borrow().iter().find(|e| e.0 == "text/plain").map(|e| e.1.clone())
    }

    /// The clipboard's text entries (MIME type, data), as a paste reads them.
    pub(crate) fn clipboard_strings(&self) -> Vec<(String, String)> {
        self.clipboard.borrow().iter().filter(|e| !e.2).map(|e| (e.0.clone(), e.1.clone())).collect()
    }

    /// Cancels any prior pending async `navigator.clipboard.write()` in this context.
    fn cancel_pending_clipboard_write(&self) {
        let Some((_, weak_page, weak_realm, cancel)) = self.clipboard_pending.borrow_mut().take() else {
            return;
        };
        if !weak_page.upgrade().is_some_and(|p| !p.is_disposed()) {
            return;
        }
        let Some(realm) = weak_realm.upgrade() else { return };
        let Ok(s) = realm.scope() else { return };
        if let Some(func) = cancel.get(&s).as_object() {
            let _ = func.call(None, &[]);
        }
    }

    /// Replaces the clipboard with text entries (copy, cut).
    pub(crate) fn write_clipboard_strings(&self, items: Vec<(String, String)>) {
        self.cancel_pending_clipboard_write();
        *self.clipboard.borrow_mut() = items.into_iter().map(|(ty, data)| (ty, data, false)).collect();
        self.clipboard_generation.set(self.clipboard_generation.get() + 1);
        self.notify_clipboard_change();
    }

    fn register_clipboard_page(&self, page: &Rc<PageDom>) {
        let mut pages = self.clipboard_pages.borrow_mut();
        pages.retain(|w| w.upgrade().is_some_and(|p| !p.is_disposed()));
        if !pages.iter().any(|w| w.upgrade().is_some_and(|p| p.id() == page.id())) {
            pages.push(Rc::downgrade(page));
        }
    }

    fn mandatory_clipboard_types(&self) -> Vec<&'static str> {
        const MANDATORY: [&str; 3] = ["text/plain", "text/html", "image/png"];
        let mut out = Vec::new();
        for (ty, _, _) in self.clipboard.borrow().iter() {
            if let Some(&std_ty) = MANDATORY.iter().find(|&&m| m == ty.as_str()) {
                if !out.contains(&std_ty) {
                    out.push(std_ty);
                }
            }
        }
        out
    }

    fn notify_clipboard_change(&self) {
        let live: Vec<Rc<PageDom>> = {
            let mut pages = self.clipboard_pages.borrow_mut();
            pages.retain(|w| w.upgrade().is_some_and(|p| !p.is_disposed()));
            pages.iter().filter_map(|w| w.upgrade()).collect()
        };
        if live.is_empty() {
            return;
        }
        let types = self.mandatory_clipboard_types();
        let change_id = self.clipboard_generation.get();
        for p in live {
            if !p.is_detached() && !p.is_prerendering() && p.hooks().is_none_or(|h| h.window_has_focus()) {
                p.pending_clipboard_change.set(false);
                dispatch_clipboard_change(&p, &types, change_id);
            } else {
                p.pending_clipboard_change.set(true);
            }
        }
    }
}

fn dispatch_clipboard_change(page: &Rc<PageDom>, types: &[&str], change_id: u64) {
    let Some(realm) = page.main_world_realm() else { return };
    let Ok(s) = realm.scope() else { return };
    let Ok(navigator) = crate::worker_scope::module_holder(&s, page) else { return };
    let Ok(Some(extras)) = s.get_hidden(navigator, "lpNavigatorExtras") else { return };
    let Some(extras) = extras.as_object() else { return };
    let Ok(fire) = extras.get("fireClipboardChange") else { return };
    let Some(fire) = fire.as_object() else { return };
    let vals: Vec<Value<'_>> = types.iter().map(|t| s.string(t)).collect();
    let Ok(arr) = s.array(&vals) else { return };
    let _ = fire.call(None, &[arr.value(), s.number(change_id as f64)]);
}

/// Fires a queued `clipboardchange` event when a document gains focus after the clipboard changed while unfocused.
pub(crate) fn flush_pending_clipboard_change(page: &Rc<PageDom>) {
    if !page.pending_clipboard_change.replace(false) {
        return;
    }
    if page.is_disposed() || page.is_detached() || page.is_prerendering() {
        return;
    }
    let services = page.context_services();
    let types = services.mandatory_clipboard_types();
    dispatch_clipboard_change(page, &types, services.clipboard_generation.get());
}

/// Member `name` (`userAgentData`, `permissions`, `clipboard`, `geolocation` or
/// `ClipboardItem`) of this realm's extras, made on first use.
/// They live on the realm's `navigator` (a hidden property), which is
/// itself kept per realm.
pub(crate) fn member<'s>(s: &Scope<'s>, page: &Rc<PageDom>, name: &str) -> JsResult<Value<'s>> {
    const KEY: &str = "lpNavigatorExtras";
    let navigator = crate::worker_scope::module_holder(s, page)?;
    let extras = match s.get_hidden(navigator, KEY)?.and_then(|v| v.as_object()) {
        Some(extras) => extras,
        None => {
            let extras = make(s)?;
            s.set_hidden(navigator, KEY, extras.value())?;
            extras
        }
    };
    if name == "clipboard" {
        page.context_services().register_clipboard_page(page);
    }
    extras.get(name)
}

/// Interface `name` of this realm's extras as the window's global: the first read makes the accessor
/// a plain data property, as an interface object is (WebIDL "interface object" property attributes).
pub(crate) fn global<'s>(s: &Scope<'s>, page: &Rc<PageDom>, name: &str) -> JsResult<Value<'s>> {
    let value = member(s, page, name)?;
    crate::lazy_module::replace(s, page, name, value)?;
    Ok(value)
}

fn make<'s>(s: &Scope<'s>) -> JsResult<pyro_js::Object<'s>> {
    let native = s.object();
    native.set_atom("worker", s.boolean(crate::worker_scope::is_worker(s)))?;
    native.set_atom("serviceWorker", s.boolean(s.global_data::<crate::worker_scope::ServiceWorkerGlobalScope>().is_some()))?;
    let clone = s.function("cloneNotificationData", |s, _, a| {
        crate::structured_clone::clone_for_storage(s, a.get(0))
    })?;
    native.set_atom("cloneNotificationData", clone.value())?;
    // The client hints, as values made here: the low-entropy ones (`brands`, `mobile`, `platform`) any document has, and
    // `uaHigh(names)`, which answers only the requested hints and only when the document's permissions policy lets it
    // see them (`ch-ua-high-entropy-values`): the script never holds the others, as text or as a value.
    let ua_low = s.function("uaLow", |s, _, _| {
        let page = crate::target::page_of(s)?;
        let data = user_agent_values(&page);
        let out = s.object();
        for name in ["brands", "mobile", "platform"] {
            out.set(name, json_to_js(s, &data[name])?)?;
        }
        Ok(out.value())
    })?;
    native.set_atom("uaLow", ua_low.value())?;
    let ua_high = s.function("uaHigh", |s, _, args| {
        let page = crate::target::page_of(s)?;
        let out = s.object();
        // The policy is asked once per call, whatever the hints (a violation is reported then).
        if !crate::permissions_policy::check_feature(s, &page, "ch-ua-high-entropy-values") {
            return Ok(out.value());
        }
        let data = user_agent_values(&page);
        let names = args.get(0).as_object().ok_or_else(|| JsError::Type("expected a list of hints".into()))?;
        for i in 0..names.get_atom("length")?.to_number()? as u32 {
            let name = names.get_index(i)?.to_string()?;
            let key = match name.as_str() {
                "architecture" => "architecture",
                "bitness" => "bitness",
                "formFactors" => "formFactors",
                "fullVersionList" => "fullVersionList",
                "model" => "model",
                "platformVersion" => "platformVersion",
                "uaFullVersion" => "uaFullVersion",
                "wow64" => "wow64",
                _ => continue,
            };
            out.set(key, json_to_js(s, &data[key])?)?;
        }
        Ok(out.value())
    })?;
    native.set_atom("uaHigh", ua_high.value())?;
    let state = s.function("permissionState", |s, _, args| {
        let page = crate::target::page_of(s)?;
        let name = args.get(0).to_string()?;
        // Permissions "permission state": a permission whose policy-controlled feature the document's permissions
        // policy does not allow (a cross-origin frame without `allow="geolocation"`) is "denied".
        if !crate::permissions_policy::feature_allowed(&page, &name) {
            return Ok(s.string("denied"));
        }
        Ok(s.string(permission_state(&page, &name).as_str()))
    })?;
    native.set_atom("permissionState", state.value())?;
    // Whether this realm is a secure context (decided natively: page script cannot replace it).
    let secure = s.function("secure", |s, _, _| {
        let page = crate::target::page_of(s)?;
        Ok(s.boolean(crate::secure_context::secure(s, &page)))
    })?;
    native.set_atom("secure", secure.value())?;
    // active(): the realm's document is fully active. topLevel(): it is the document of a top-level browsing
    // context (Keyboard Lock only works from one).
    let active = s.function("active", |s, _, _| Ok(s.boolean(crate::target::page_of(s)?.is_fully_active())))?;
    native.set_atom("active", active.value())?;
    let feature_allowed = s.function("featureAllowed", |s, _, a| {
        let page = crate::target::page_of(s)?;
        let name = crate::util::dom_string(a.get(0))?;
        Ok(s.boolean(crate::permissions_policy::check_feature(s, &page, &name)))
    })?;
    native.set_atom("featureAllowed", feature_allowed.value())?;
    let top_level = s.function("topLevel", |s, _, _| {
        Ok(s.boolean(matches!(crate::target::page_of(s)?.container(), crate::page::FrameContainer::Top)))
    })?;
    native.set_atom("topLevel", top_level.value())?;
    let set_kb_lock = s.function("setKeyboardLock", |s, _, a| {
        if let Ok(page) = crate::target::page_of(s) {
            page.set_keyboard_locked(a.get(0).to_bool());
        }
        Ok(s.undefined())
    })?;
    native.set_atom("setKeyboardLock", set_kb_lock.value())?;
    let has_tuple_origin = s.function("hasTupleOrigin", |s, _, _| {
        let page = crate::target::page_of(s)?;
        Ok(s.boolean(crate::storage::tuple_origin(s, &page).is_some()))
    })?;
    native.set_atom("hasTupleOrigin", has_tuple_origin.value())?;
    let has_activation = s.function("hasActivation", |s, _, _| {
        Ok(s.boolean(crate::target::page_of(s)?.has_transient_activation()))
    })?;
    native.set_atom("hasActivation", has_activation.value())?;
    let has_sticky_activation = s.function("hasStickyActivation", |s, _, _| {
        Ok(s.boolean(crate::target::page_of(s)?.has_dom_sticky_activation()))
    })?;
    native.set_atom("hasStickyActivation", has_sticky_activation.value())?;
    let same_origin_ancestors = s.function("sameOriginAncestors", |s, _, _| {
        let page = crate::target::page_of(s)?;
        Ok(s.boolean(!page.is_nested_frame() || page.hooks().is_none_or(|h| h.autofocus_same_origin_ancestors())))
    })?;
    native.set_atom("sameOriginAncestors", same_origin_ancestors.value())?;
    let consume_activation = s.function("consumeActivation", |s, _, _| {
        let page = crate::target::page_of(s)?;
        let ok = page.has_transient_activation();
        if ok {
            page.consume_transient_activation();
        }
        Ok(s.boolean(ok))
    })?;
    native.set_atom("consumeActivation", consume_activation.value())?;
    let base_url = s.function("baseURL", |s, _, _| {
        let page = crate::target::page_of(s)?;
        let url = page
            .dom
            .borrow()
            .document_base_url(page.document())
            .ok()
            .map(str::to_owned)
            .unwrap_or_default();
        Ok(s.string(&url))
    })?;
    native.set_atom("baseURL", base_url.value())?;
    let cross_origin_subframe = s.function("crossOriginSubframe", |s, _, _| {
        let mut cur = crate::target::page_of(s)?;
        let my_origin = crate::storage::tuple_origin(s, &cur);
        let mut cross = false;
        while let crate::page::FrameContainer::Frame(parent, _) = cur.container() {
            let parent_origin = crate::storage::tuple_origin(s, &parent);
            if my_origin.is_none() || parent_origin.is_none() || my_origin != parent_origin {
                cross = true;
                break;
            }
            cur = parent;
        }
        Ok(s.boolean(cross))
    })?;
    native.set_atom("crossOriginSubframe", cross_origin_subframe.value())?;
    let on_device_speech_allowed = s.function("onDeviceSpeechAllowed", |s, _, _| {
        let mut cur = crate::target::page_of(s)?;
        let mut allowed = true;
        while let crate::page::FrameContainer::Frame(parent, owner) = cur.container() {
            if let Some(allow_attr) =
                parent.dom.borrow().element(owner).ok().and_then(|e| e.attr("allow").map(str::to_owned))
            {
                for directive in allow_attr.split(';') {
                    let mut tokens = directive.split_whitespace();
                    if tokens.next().is_some_and(|f| f.eq_ignore_ascii_case("on-device-speech-recognition"))
                        && tokens.any(|t| t == "'none'")
                    {
                        allowed = false;
                        break;
                    }
                }
            }
            if !allowed {
                break;
            }
            cur = parent;
        }
        Ok(s.boolean(allowed))
    })?;
    native.set_atom("onDeviceSpeechAllowed", on_device_speech_allowed.value())?;
    // policy(feature): whether the document's permissions policy lets it use `feature`; a refusal is
    // also reported (`crate::permissions_policy::check_feature`).
    let policy = s.function("policy", |s, _, args| {
        let page = crate::target::page_of(s)?;
        Ok(s.boolean(crate::permissions_policy::check_feature(s, &page, &args.get(0).to_string()?)))
    })?;
    native.set_atom("policy", policy.value())?;
    let watch = s.function("watchPermissions", |s, _, args| {
        let page = crate::target::page_of(s)?;
        let refresh = args.get(0);
        page.permission_watchers.borrow_mut().push((s.realm().downgrade(), Persistent::new(s, refresh)));
        page.context_services().watch(&page);
        Ok(s.undefined())
    })?;
    native.set_atom("watchPermissions", watch.value())?;
    // The clipboard is one per browser context, shared by every origin of it: a document reads or writes it only when
    // its permissions policy lets it (`clipboard-read` and `clipboard-write` default to `self`, so a cross-origin frame
    // needs `allow`) and, for reading, the permission is granted. Decided here, not by the script that asks.
    let read = s.function("clipboardRead", |s, _, _| {
        let page = crate::target::page_of(s)?;
        if page.is_prerendering()
            || !crate::permissions_policy::feature_allowed(&page, "clipboard-read")
            || permission_state(&page, "clipboard-read") != PermissionSetting::Granted
        {
            return Ok(s.null());
        }
        let services = page.context_services();
        let entries = services.clipboard.borrow();
        let mut out = String::from("[");
        for (i, (ty, data, binary)) in entries.iter().enumerate() {
            let sep = if i == 0 { "" } else { "," };
            let _ = write!(out, "{sep}[{},{},{binary}]", quote(ty), quote(data));
        }
        out.push(']');
        Ok(s.string(&out))
    })?;
    native.set_atom("clipboardRead", read.value())?;
    let writable = s.function("clipboardWritable", |s, _, _| {
        let page = crate::target::page_of(s)?;
        Ok(s.boolean(clipboard_writable(&page)))
    })?;
    native.set_atom("clipboardWritable", writable.value())?;
    let write = s.function("clipboardWrite", |s, _, args| {
        let page = crate::target::page_of(s)?;
        if !clipboard_writable(&page) {
            return Err(JsError::dom("NotAllowedError", "Write permission denied."));
        }
        let parsed = s.parse_json(&args.get(0).to_string()?).and_then(|v| v.as_object());
        let parsed = parsed.ok_or_else(|| JsError::Type("invalid clipboard data".into()))?;
        let mut entries = Vec::new();
        for i in 0..parsed.get_atom("length")?.to_number()? as u32 {
            let entry =
                parsed.get_index(i)?.as_object().ok_or_else(|| JsError::Type("invalid clipboard data".into()))?;
            entries.push((
                entry.get_index(0)?.to_string()?,
                entry.get_index(1)?.to_string()?,
                entry.get_index(2)?.to_bool(),
            ));
        }
        let services = page.context_services();
        if !args.get(1).is_undefined() {
            let seq = args.get(1).to_number()? as u64;
            let mut pending = services.clipboard_pending.borrow_mut();
            if pending.as_ref().is_some_and(|p| p.0 == seq) {
                *pending = None;
            }
        }
        *services.clipboard.borrow_mut() = entries;
        services.clipboard_generation.set(services.clipboard_generation.get() + 1);
        services.notify_clipboard_change();
        Ok(s.undefined())
    })?;
    native.set_atom("clipboardWrite", write.value())?;
    let start_write = s.function("clipboardStartWrite", |s, _, args| {
        let page = crate::target::page_of(s)?;
        let services = page.context_services();
        services.cancel_pending_clipboard_write();
        let seq = services.clipboard_write_seq.get() + 1;
        services.clipboard_write_seq.set(seq);
        let cancel = pyro_js::Persistent::new(s, args.get(0));
        *services.clipboard_pending.borrow_mut() = Some((seq, std::rc::Rc::downgrade(&page), s.realm().downgrade(), cancel));
        Ok(s.number(seq as f64))
    })?;
    native.set_atom("clipboardStartWrite", start_write.value())?;
    let is_pending = s.function("clipboardIsPending", |s, _, args| {
        let seq = args.get(0).to_number()? as u64;
        let page = crate::target::page_of(s)?;
        let services = page.context_services();
        let ok = services.clipboard_pending.borrow().as_ref().is_some_and(|p| p.0 == seq);
        Ok(s.boolean(ok))
    })?;
    native.set_atom("clipboardIsPending", is_pending.value())?;
    let clear_pending = s.function("clipboardClearPending", |s, _, args| {
        let seq = args.get(0).to_number()? as u64;
        let page = crate::target::page_of(s)?;
        let services = page.context_services();
        let mut pending = services.clipboard_pending.borrow_mut();
        if pending.as_ref().is_some_and(|p| p.0 == seq) {
            *pending = None;
        }
        Ok(s.undefined())
    })?;
    native.set_atom("clipboardClearPending", clear_pending.value())?;
    let cancel_pending = s.function("clipboardCancelPending", |s, _, _| {
        crate::target::page_of(s)?.context_services().cancel_pending_clipboard_write();
        Ok(s.undefined())
    })?;
    native.set_atom("clipboardCancelPending", cancel_pending.value())?;
    let generation = s.function("clipboardGeneration", |s, _, _| {
        let page = crate::target::page_of(s)?;
        Ok(s.number(page.context_services().clipboard_generation.get() as f64))
    })?;
    native.set_atom("clipboardGeneration", generation.value())?;
    // Reading or writing the clipboard from a document that is no longer in a frame does nothing.
    // Capture the clipboard's own page (not the caller's realm) so cross-frame calls on a detached
    // iframe's clipboard detect detachment (WPT clipboard-apis/detached-iframe/*).
    let own_page = std::rc::Rc::downgrade(&crate::target::page_of(s)?);
    let detached = s.function("detached", move |s, _, _| {
        Ok(s.boolean(own_page.upgrade().is_none_or(|p| p.is_detached() || !p.is_fully_active())))
    })?;
    native.set_atom("detached", detached.value())?;
    // ClipboardItems are shared by same-origin realms: an iframe's clipboard writes its parent's items.
    native.set_atom("itemSlot", crate::streams::shared_slot(s, &*crate::target::page_of(s)?, "ClipboardItem")?)?;
    let position = s.function("geolocationPosition", |s, _, _| {
        let page = crate::target::page_of(s)?;
        let services = page.context_services();
        let fix = services.geolocation.borrow();
        let Some(Some(fix)) = fix.as_ref() else { return Ok(s.null()) };
        let result = s.object();
        result.set_atom("latitude", s.number(fix.latitude))?;
        result.set_atom("longitude", s.number(fix.longitude))?;
        result.set_atom("accuracy", s.number(fix.accuracy))?;
        let optional = |v: Option<f64>| v.map_or(s.null(), |v| s.number(v));
        result.set_atom("altitude", optional(fix.altitude))?;
        result.set_atom("altitudeAccuracy", optional(fix.altitude_accuracy))?;
        result.set_atom("heading", optional(fix.heading))?;
        result.set_atom("speed", optional(fix.speed))?;
        Ok(result.value())
    })?;
    native.set_atom("geolocationPosition", position.value())?;
    let check_image = s.function("checkImageSource", |s, _, args| {
        let page = crate::target::page_of(s)?;
        crate::canvas::check_shape_detection_source(s, &page, args.get(0))?;
        Ok(s.undefined())
    })?;
    native.set_atom("checkImageSource", check_image.value())?;
    let when_activated = s.function("whenActivated", |s, _, a| {
        let page = crate::target::page_of(s)?;
        crate::lifecycle::defer_js_until_activated(s, &page, a.get(0))
    })?;
    native.set_atom("whenActivated", when_activated.value())?;
    let prerendering = s.function("prerendering", |s, _, _| {
        Ok(s.boolean(crate::target::page_of(s).is_ok_and(|p| p.is_prerendering())))
    })?;
    native.set_atom("prerendering", prerendering.value())?;

    // Rooted while the factory runs (the functions are only referenced by
    // `native`, itself an argument).
    let root = Persistent::new(s, native.value());
    let factory =
        s.eval(include_str!("navigator_extras.js"), Some("pyro://internal/navigator-extras.js"), 1)?;
    let factory = factory.as_object().ok_or_else(|| JsError::Type("navigator extras factory".into()))?;
    let extras = factory.call(None, &[root.get(s)])?;
    extras.as_object().ok_or_else(|| JsError::Type("navigator extras".into()))
}

/// Whether the document may write the context's clipboard: its permissions policy allows `clipboard-write` and the
/// permission is not denied.
fn clipboard_writable(page: &PageDom) -> bool {
    !page.is_prerendering()
        && crate::permissions_policy::feature_allowed(page, "clipboard-write")
        && permission_state(page, "clipboard-write") != PermissionSetting::Denied
}

pub(crate) fn permission_state(page: &PageDom, name: &str) -> PermissionSetting {
    if name == "notifications" && page.hooks().is_some_and(|h| !h.autofocus_same_origin_ancestors()) {
        return PermissionSetting::Denied;
    }
    if name == "storage-access" {
        // What `query()` reports: a denial is hidden behind "prompt" (Storage Access API, privacy).
        return match crate::storage_access::permission(page) {
            PermissionSetting::Denied => PermissionSetting::Prompt,
            state => state,
        };
    }
    let origin = crate::storage::document_origin(page);
    page.context_services().state(origin.as_deref(), name)
}

/// The client hints `navigator.userAgentData` reports: the override's
/// metadata; none for a user agent overridden without metadata (as Chrome);
/// else the browser's own, derived from its user agent string. Fields the
/// metadata leaves out are filled by [`UserAgentMetadata::json`].
pub fn user_agent_metadata(page: &PageDom) -> UserAgentMetadata {
    let identity = page.identity.borrow();
    match identity.value.as_ref() {
        Some(v) if v.metadata.is_some() => v.metadata.clone().unwrap_or_default(),
        Some(v) if !v.user_agent.is_empty() => UserAgentMetadata::empty(),
        _ => {
            drop(identity);
            UserAgentMetadata::from_user_agent(&crate::window::user_agent(page), &crate::window::platform(page))
        }
    }
}

/// [`user_agent_metadata`] as JSON, with left-out fields taken from the
/// browser's own hints (its default agent, not the override's).
/// The client hints of the page as a JSON value (the one [`user_agent_json`] writes).
fn user_agent_values(page: &PageDom) -> serde_json::Value {
    serde_json::from_str(&user_agent_json(page)).unwrap_or(serde_json::Value::Null)
}

/// A JSON value as a script value: strings, booleans, numbers, arrays and objects (null for `null`).
fn json_to_js<'s>(s: &Scope<'s>, v: &serde_json::Value) -> JsResult<Value<'s>> {
    use serde_json::Value as J;
    Ok(match v {
        J::Null => s.null(),
        J::Bool(b) => s.boolean(*b),
        J::Number(n) => s.number(n.as_f64().unwrap_or(0.0)),
        J::String(t) => s.string(t),
        J::Array(items) => {
            let values = items.iter().map(|i| json_to_js(s, i)).collect::<JsResult<Vec<_>>>()?;
            s.array(&values)?.value()
        }
        J::Object(members) => {
            let out = s.object();
            for (key, value) in members {
                out.set(key, json_to_js(s, value)?)?;
            }
            out.value()
        }
    })
}

fn user_agent_json(page: &PageDom) -> String {
    user_agent_metadata(page).json(|| {
        let agent = page
            .net
            .borrow()
            .as_ref()
            .map(|n| n.user_agent())
            .unwrap_or_else(|| pyro_net::NetConfig::default().user_agent);
        UserAgentMetadata::from_user_agent(&agent, &crate::window::platform(page))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter().map(|(b, v)| (b.to_string(), v.to_string())).collect()
    }

    #[test]
    fn chrome_agents_get_chromium_brand_lists() {
        // Measured on headless Chrome 156 (HeadlessChrome agent, "Google
        // Chrome" brand): "Not:A-Brand";v="8", "Chromium";v="156", ...
        let ua = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) HeadlessChrome/156.0.8078.80 Safari/537.36";
        let m = UserAgentMetadata::from_user_agent(ua, "MacIntel");
        assert_eq!(m.brands, Some(pairs(&[("Not:A-Brand", "8"), ("Chromium", "156"), ("Google Chrome", "156")])));
        assert_eq!(
            m.full_version_list.unwrap(),
            pairs(&[("Not:A-Brand", "8.0.0.0"), ("Chromium", "156.0.8078.80"), ("Google Chrome", "156.0.8078.80")])
        );
        assert_eq!((m.platform.as_str(), m.mobile, m.full_version.as_deref()), ("macOS", false, Some("156.0.8078.80")));
        // Other majors change the GREASE brand and the order (seed % 6).
        let m = UserAgentMetadata::from_user_agent(
            "Mozilla/5.0 (Linux; Android 14) Chrome/121.0.0.0 Mobile Safari/537.36",
            "Linux armv8l",
        );
        assert_eq!(m.brands, Some(pairs(&[("Not A(Brand", "99"), ("Google Chrome", "121"), ("Chromium", "121")])));
        assert_eq!((m.platform.as_str(), m.mobile), ("Android", true));
        assert_eq!(
            UserAgentMetadata::from_user_agent("Mozilla/5.0 (compatible; pyro/1)", "MacIntel").brands,
            Some(Vec::new())
        );
    }

    #[test]
    fn client_hint_headers_are_structured_strings() {
        let metadata = UserAgentMetadata {
            brands: Some(pairs(&[("X", "1"), ("Q\"u\\o", "2")])),
            platform: "Android".into(),
            mobile: true,
            ..Default::default()
        };
        let headers: Vec<(String, String)> = crate::identity::client_hint_headers(&metadata)
            .into_iter()
            .map(|(n, v)| (n.to_string(), v.to_str().unwrap().to_owned()))
            .collect();
        assert_eq!(
            headers,
            pairs(&[
                ("sec-ch-ua", r#""X";v="1", "Q\"u\\o";v="2""#),
                ("sec-ch-ua-mobile", "?1"),
                ("sec-ch-ua-platform", "\"Android\""),
            ])
        );
        // No brands: no Sec-CH-UA.
        let none = crate::identity::client_hint_headers(&UserAgentMetadata::default());
        assert_eq!(
            none.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(),
            ["sec-ch-ua-mobile", "sec-ch-ua-platform"]
        );
    }

    #[test]
    fn permission_table_prefers_the_origin_then_every_origin_then_defaults() {
        let services = ContextServices::default();
        assert_eq!(services.state(None, "clipboard-write"), PermissionSetting::Granted);
        assert_eq!(services.state(Some("https://a.example"), "clipboard-read"), PermissionSetting::Prompt);
        services.grant(Some("https://a.example".into()), &["geolocation".into()]);
        assert_eq!(services.state(Some("https://a.example"), "geolocation"), PermissionSetting::Granted);
        assert_eq!(services.state(Some("https://a.example"), "clipboard-write"), PermissionSetting::Denied);
        assert_eq!(services.state(Some("https://b.example"), "geolocation"), PermissionSetting::Prompt);
        services.set(None, "geolocation", PermissionSetting::Denied);
        assert_eq!(services.state(Some("https://b.example"), "geolocation"), PermissionSetting::Denied);
        services.reset();
        assert_eq!(services.state(Some("https://a.example"), "geolocation"), PermissionSetting::Prompt);
    }
}
