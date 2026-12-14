//! The value `window.open` returns: the opener's stand-in for the popup's
//! WindowProxy.
//!
//! Each page has its own JS context and DOM, and the popup page does not
//! exist when `window.open` returns: the embedder creates it from the
//! request, later. [`PopupState`] is what the two sides share, and
//! [`PopupTicket`] is held by whoever is responsible for the page, the
//! pending request first and then the embedder's record of the page. A
//! dropped ticket (request refused, or page gone) reads as `closed`. The
//! embedder attaches the popup's current document to the ticket
//! (`attach_page`), from which point the stand-in reaches the real page.
//!
//! The opener gets a WindowProxy (`wrap_popup`): a proxy whose internal
//! methods follow HTML. Same origin, every property operation (get, set,
//! has, delete, define, describe, list, prototype) goes to the popup's
//! global, and functions read through it run with that global as `this`;
//! cross origin, only CrossOriginProperties are there (`window`, `self`,
//! `frames`, `top`, `parent`, `location` (settable), `opener`, `closed`,
//! `length`, `close()`, `focus()`, `blur()`, `postMessage()`) and anything
//! else, writes and definitions included, throws SecurityError. Behind it
//! the stand-in (`PopupWindow`) answers what holds whatever the popup's
//! page: `closed`, `close()`, `focus()`/`blur()`, `location` (`href`,
//! `assign`, `replace`, `toString`, or assigning `location` itself),
//! `opener`, `postMessage` (delivered to the popup's document when it
//! exists), `fetch`, `localStorage` and `sessionStorage`, and, while the
//! popup has no page, every read (other names undefined; expandos stay on
//! the proxy).
//!
//! Before the page exists, `fetch` runs in the opener's realm (the initial
//! about:blank document shares the opener's origin and base URL, so the
//! result is the same apart from the Response's realm) and `sessionStorage`
//! is the copy the popup will adopt, taken when `window.open` ran. All JS
//! contexts of a browser thread share one VM, so values cross realms as they
//! are (the same way same-origin frames reach each other).
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use pyro_js::{Args, ClassDef, JsClass, JsError, JsResult, NoParent, Scope, Value};

use crate::page::PageDom;
use crate::storage::StorageNamespace;

thread_local! {
    /// How many top-level documents of this thread name a COOP reporting endpoint
    /// (`Cross-Origin-Opener-Policy[-Report-Only]: ...; report-to="x"`): while none does, a
    /// cross-window property access costs this read and nothing else.
    static COOP_REPORTING_DOCUMENTS: Cell<usize> = const { Cell::new(0) };
}

/// The embedder's count of documents naming a COOP reporting endpoint changed by `delta` (see
/// [`note_window_access`]).
pub fn coop_reporting_documents(delta: isize) {
    let active = COOP_REPORTING_DOCUMENTS.with(|c| {
        c.set(c.get().saturating_add_signed(delta));
        c.get() != 0
    });
    // The WindowProxy helpers of every realm read the engine's flag, not this count.
    pyro_js::set_coop_reporting(active);
}

/// Whether some document names a COOP reporting endpoint.
#[inline]
pub fn coop_reporting_active() -> bool {
    COOP_REPORTING_DOCUMENTS.with(|c| c.get() != 0)
}

/// The reserved property name through which helpers.js tells a stand-in which property of its window
/// the script reached (`windowProxy`, `crossOriginWindow`): the rest of the name is the property
/// (`blur`, `indexed`, `named`, `named:<name>`). Never a name a page can reach: a stand-in is not
/// handed to page code.
pub const ACCESS_NOTE: &str = "\0coop:";

/// Script of the running (incumbent) window reached `property` of the window whose document is
/// `target` (a WindowProxy property of HTML's CrossOriginProperties, `indexed` or `named`): COOP
/// access reporting (`PageHooks::coop_access`). Nothing happens, at the cost of one thread-local
/// read, while no document names a COOP reporting endpoint, and when `target` is the running window's
/// own document.
pub fn note_window_access(target: &Rc<PageDom>, property: &str) {
    note_access(target, property, false);
}

/// The same for a method of the window's own class that the script CALLED (`w.blur()` on a
/// same-origin window): the engine's stack position of such a call is the `(`, not the property
/// read before it, which the report's source location must be told apart by.
pub fn note_window_call(target: &Rc<PageDom>, property: &str) {
    note_access(target, property, true);
}

fn note_access(target: &Rc<PageDom>, property: &str, called: bool) {
    if !coop_reporting_active() {
        return;
    }
    let Some(realm) = pyro_js::entry_realm() else { return };
    let Ok(entry) = realm.scope() else { return };
    let Ok(accessor) = crate::target::page_of(&entry) else { return };
    if Rc::ptr_eq(&accessor, target) {
        return;
    }
    let (Some(accessor_hooks), Some(target_side)) = (accessor.hooks(), target.hooks().and_then(|h| h.coop_side())) else {
        return;
    };
    accessor_hooks.coop_access(&entry, target, &*target_side, property, called);
}

/// The opener's view of a popup.
pub struct PopupState {
    closed: Cell<bool>,
    /// The popup's current URL; about:blank until its first commit.
    url: RefCell<String>,
    /// Browsing context name (`window.open`'s second argument, "" for `_blank`).
    name: String,
    /// The popup's session storage: a copy of the opener's taken when
    /// `window.open` ran (HTML "create a new top-level traversable" copies
    /// the session storage of the opener's top-level traversable).
    session: StorageNamespace,
    /// The popup's current document, once the embedder created the page.
    page: RefCell<Weak<PageDom>>,
    /// The embedder attached a document to the popup at some point (`PopupTicket::attach_page`).
    attached: Cell<bool>,
    /// The opener set the popup's `opener` to null (`popup.opener = null`,
    /// before the popup's page existed or since): it reads null on both sides.
    opener_cleared: Cell<bool>,
    /// A navigation of the popup's top-level frame left its browsing context group (HTML
    /// "check if COOP values require a browsing context group switch", `PopupTicket::sever`): the
    /// opener sees a closed window (`closed`, no `length`, no `name`, no document, no messages)
    /// and the popup's `opener` is null.
    severed: Cell<bool>,
    /// The popup's initial about:blank document, made by the embedder when
    /// `window.open` ran (HTML creates it synchronously), until the embedder
    /// turns it into the popup page (`PopupTicket::take_prebuilt`).
    prebuilt: RefCell<Option<Box<dyn std::any::Any>>>,
    /// The sandboxing flags the popup's documents take from its creator (HTML "popup sandboxing
    /// flag set"), as the embedder encodes them; 0 for none.
    sandbox: Cell<u32>,
    /// The embedder's id of the child frame whose document opened the popup by following a link
    /// or submitting a form (None: the top-level frame, or `window.open`, which records it itself).
    opener_child: Cell<Option<u64>>,
    /// The popup is a Document Picture-in-Picture window (`open_document_pip`): it closes when it is
    /// navigated to another document.
    document_pip: Cell<bool>,
    /// The policy container of the document that asked this popup to navigate to a local-scheme `url`
    /// (`window.open(url, name)`, a link, `popup.location`), taken by that navigation's commit: its CSP is
    /// the new document's (HTML "determining navigation params policy container"; the embedder, which
    /// starts the load, knows nothing of it).
    navigator_csp: RefCell<Option<(String, String, std::sync::Arc<crate::csp::InheritedCsp>)>>,
    /// The origin and document base URL of the document that asked this popup to navigate to an
    /// `about:blank` URL (`popup.location`, `window.open`), taken by that navigation's commit.
    navigator_about_base: RefCell<Option<(String, String, String)>>,
    /// The inherited COOP response of the document that asked this popup to navigate to `about:blank`.
    navigator_coop: RefCell<Option<(String, Box<dyn std::any::Any>)>>,
    /// Cached BarProp objects of the popup's last attached document so they stay reachable with
    /// `visible === false` after the popup is closed and discarded.
    bar_props: RefCell<Option<Rc<RefCell<[Option<pyro_js::Persistent>; 6]>>>>,
    /// True when `window.open("about:blank")` explicitly requested an `about:blank` navigation.
    explicit_blank: Cell<bool>,
}

impl std::fmt::Debug for PopupState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PopupState")
            .field("closed", &self.closed.get())
            .field("url", &self.url.borrow())
            .field("name", &self.name)
            .finish()
    }
}

impl PopupState {
    /// Closed, or no longer in the opener's browsing context group: a closed window to the opener.
    pub(crate) fn is_closed(&self) -> bool {
        self.closed.get() || self.severed.get()
    }

    /// HTML "discard a browsing context" has run: the popup was closed and its document is gone.
    /// Until then (`window.close()` only queues the discard) the window still has its opener,
    /// parent and top; afterwards `opener`, `parent` and `top` read null.
    pub(crate) fn is_discarded(&self) -> bool {
        self.is_closed() && self.attached.get() && self.page().is_none()
    }

    /// `navigator`'s document asks this popup to navigate to `url`: a local-scheme one (`about:blank`,
    /// `blob:`, `data:`) will take that document's policy container, which is noted now (as the navigation
    /// begins), not read when it commits. Any other URL notes nothing, and drops an earlier note.
    pub(crate) fn note_navigator(&self, navigator: &PageDom, url: &str) {
        let local = ["about:blank", "blob:", "data:"]
            .iter()
            .any(|scheme| url.get(..scheme.len()).is_some_and(|prefix| prefix.eq_ignore_ascii_case(scheme)));
        *self.navigator_csp.borrow_mut() = local.then(|| {
            (url.to_owned(), navigator.navigation_initiator_origin(), std::sync::Arc::new(crate::csp::InheritedCsp::of(navigator)))
        });
        let blank = url.get(..11).is_some_and(|prefix| prefix.eq_ignore_ascii_case("about:blank"));
        *self.navigator_about_base.borrow_mut() = blank.then(|| {
            let base = navigator
                .dom
                .borrow()
                .document_base_url(navigator.document())
                .map(str::to_owned)
                .unwrap_or_else(|_| "about:blank".to_owned());
            (url.to_owned(), navigator.navigation_initiator_origin(), base)
        });
        *self.navigator_coop.borrow_mut() = if blank {
            navigator.hooks().and_then(|h| h.blank_navigation_coop()).map(|c| (url.to_owned(), c))
        } else {
            None
        };
    }

    /// The popup's live document, if the page exists (and the opener may still reach it).
    pub(crate) fn page(&self) -> Option<Rc<PageDom>> {
        if self.severed.get() {
            return None;
        }
        self.page.borrow().upgrade().filter(|p| !p.is_disposed() && !p.is_detached())
    }

    /// The popup's document while its realm may still be lingering after close.
    pub(crate) fn lingering_page(&self) -> Option<Rc<PageDom>> {
        if self.severed.get() {
            return None;
        }
        self.page.borrow().upgrade().filter(|p| !p.is_disposed())
    }
}

/// Ownership of a popup page; see the module docs.
#[derive(Debug)]
pub struct PopupTicket(Rc<PopupState>);

impl PopupTicket {
    pub(crate) fn new(name: String, session: StorageNamespace) -> (Rc<Self>, Rc<PopupState>) {
        let state = Rc::new(PopupState {
            closed: Cell::new(false),
            url: RefCell::new("about:blank".to_owned()),
            name,
            session,
            page: RefCell::new(Weak::new()),
            attached: Cell::new(false),
            opener_cleared: Cell::new(false),
            severed: Cell::new(false),
            prebuilt: RefCell::new(None),
            sandbox: Cell::new(0),
            opener_child: Cell::new(None),
            document_pip: Cell::new(false),
            navigator_csp: RefCell::new(None),
            navigator_about_base: RefCell::new(None),
            navigator_coop: RefCell::new(None),
            bar_props: RefCell::new(None),
            explicit_blank: Cell::new(false),
        });
        (Rc::new(Self(state.clone())), state)
    }

    pub fn is_for(&self, popup: &Rc<PopupState>) -> bool {
        Rc::ptr_eq(&self.0, popup)
    }

    /// The popup committed `url`.
    pub fn set_url(&self, url: &str) {
        *self.0.url.borrow_mut() = url.to_owned();
    }

    pub fn note_explicit_blank(&self) {
        self.0.explicit_blank.set(true);
    }

    pub fn explicit_blank(&self) -> bool {
        self.0.explicit_blank.get()
    }

    /// The browsing context name the popup was opened with ("" for `_blank`).
    pub fn name(&self) -> &str {
        &self.0.name
    }

    /// The popup sandboxing flag set the embedder recorded for the popup (0: none).
    pub fn sandbox_bits(&self) -> u32 {
        self.0.sandbox.get()
    }
    pub fn set_sandbox_bits(&self, bits: u32) {
        self.0.sandbox.set(bits);
    }

    /// The child frame of the opener page that opened the popup (`PopupState::opener_child`).
    pub fn opener_child(&self) -> Option<u64> {
        self.0.opener_child.get()
    }
    pub fn set_opener_child(&self, child: Option<u64>) {
        self.0.opener_child.set(child);
    }

    /// The session storage namespace the popup page must use.
    pub fn session_storage(&self) -> StorageNamespace {
        self.0.session.clone()
    }

    /// Whether the popup's `window.opener` reads null: the opener set `popup.opener = null`, or
    /// the popup left the opener's browsing context group (`sever`).
    pub fn opener_cleared(&self) -> bool {
        self.0.opener_cleared.get() || self.0.severed.get()
    }
    pub fn clear_opener(&self) {
        self.0.opener_cleared.set(true);
    }

    /// The popup's top-level frame navigated to a document in a new browsing context group
    /// (Cross-Origin-Opener-Policy): the opener's WindowProxy for it reports a closed window from
    /// now on, and the popup has no opener.
    pub fn sever(&self) {
        self.0.severed.set(true);
    }

    /// Whether the popup left its opener's browsing context group (`sever`).
    pub fn is_severed(&self) -> bool {
        self.0.severed.get()
    }

    /// The popup page's current document (each navigation attaches the new
    /// one), through which the opener's stand-in reaches the popup.
    pub fn attach_page(&self, page: &Rc<PageDom>) {
        *self.0.page.borrow_mut() = Rc::downgrade(page);
        *self.0.bar_props.borrow_mut() = Some(page.bar_props.clone());
        self.0.attached.set(true);
    }

    /// Keeps the embedder's popup page made ahead of its creation (its
    /// initial about:blank document, already attached with `attach_page`).
    pub fn set_prebuilt(&self, prebuilt: Box<dyn std::any::Any>) {
        *self.0.prebuilt.borrow_mut() = Some(prebuilt);
    }

    /// The popup page made ahead, once.
    pub fn take_prebuilt(&self) -> Option<Box<dyn std::any::Any>> {
        self.0.prebuilt.borrow_mut().take()
    }

    /// The origin and policy container of the document that asked the popup to navigate to exactly `url`
    /// (a local-scheme one): the navigation that commits it is that document's (`note_navigator`). The note
    /// is SPENT whatever `url` is: the commit of any other navigation of the popup drops it unused.
    pub fn take_navigator_csp(&self, url: &str) -> Option<(String, std::sync::Arc<crate::csp::InheritedCsp>)> {
        let (noted, origin, csp) = self.0.navigator_csp.borrow_mut().take()?;
        (noted == url).then_some((origin, csp))
    }

    /// Drops the navigator's note: its navigation committed nothing (`take_navigator_csp`).
    pub fn clear_navigator_csp(&self) {
        self.0.navigator_csp.borrow_mut().take();
        self.0.navigator_about_base.borrow_mut().take();
        self.0.navigator_coop.borrow_mut().take();
    }

    /// The origin and document base URL of the document that asked the popup to navigate to `url`
    /// (`about:blank`), spent on commit.
    pub fn take_navigator_about_base(&self, url: &str) -> Option<(String, String)> {
        let (noted, origin, base) = self.0.navigator_about_base.borrow_mut().take()?;
        (noted == url).then_some((origin, base))
    }

    /// The inherited COOP response of the document that asked the popup to navigate to `url`
    /// (`about:blank`), spent on commit.
    pub fn take_navigator_coop(&self, url: &str) -> Option<Box<dyn std::any::Any>> {
        let (noted, coop) = self.0.navigator_coop.borrow_mut().take()?;
        (noted == url).then_some(coop)
    }
}

impl PopupTicket {
    /// The popup's WindowProxy stand-in as `opener` (the opener's document)
    /// sees it in `s`'s realm: the object its `window.open` returned.
    pub fn window_in<'s>(&self, s: &Scope<'s>, opener: &Rc<PageDom>) -> JsResult<Value<'s>> {
        wrap_popup(s, opener, &self.0)
    }
}

impl Drop for PopupTicket {
    fn drop(&mut self) {
        self.0.closed.set(true);
    }
}

impl PartialEq for PopupTicket {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for PopupTicket {}

/// What the opener asked of its popup through the returned object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PopupCommand {
    Close,
    Navigate(String),
    /// A named-window navigation initiated by window.open, with its caller's
    /// referrer source and policy captured before the navigation task runs.
    /// `initiator` is the serialized origin of the caller's document ("null" when opaque): who started the
    /// navigation, whatever the referrer says.
    OpenNamed { url: String, referrer: Option<String>, policy: pyro_net::ReferrerPolicy, initiator: String },
}

#[derive(Clone)]
pub struct PopupData {
    /// The opener's document: URLs resolve against it and origins compare to it.
    page: Rc<PageDom>,
    popup: Rc<PopupState>,
}

impl PopupData {
    pub(crate) fn new(page: &Rc<PageDom>, popup: Rc<PopupState>) -> Self {
        Self { page: page.clone(), popup }
    }

    fn navigate(&self, url: &str) -> JsResult<()> {
        // HTML "allowed by sandboxing to navigate": a sandboxed document (the sandboxed navigation
        // browsing context flag, set by any `sandbox`) may navigate an auxiliary browsing context
        // only when it is that context's one permitted sandboxed navigator, its creator. Script of
        // another document that got hold of this object (a sandboxed frame of the opener) is not.
        let entry = pyro_js::entry_realm();
        let incumbent = entry
            .as_ref()
            .and_then(|realm| realm.scope().ok())
            .and_then(|scope| crate::target::page_of(&scope).ok());
        // (No incumbent window to judge: refused, not allowed.)
        if incumbent.as_ref().is_none_or(|source| !Rc::ptr_eq(source, &self.page) && source.navigation_sandboxed()) {
            return Err(JsError::dom(
                "SecurityError",
                "The frame attempting navigation is sandboxed and is not allowed to navigate this popup.",
            ));
        }
        let resolved = {
            let dom = self.page.dom.borrow();
            crate::html::resolve_url(&dom, self.page.document(), url)
        };
        let parsed = pyro_net::Url::parse(&resolved)
            .map_err(|_| JsError::dom("SyntaxError", format!("'{url}' is not a valid URL.")))?;
        // A javascript: URL runs in the popup's document if same-origin and allowed by both
        // initiator and target CSP.
        if parsed.scheme() == "javascript" {
            if !self.popup.is_closed() && self.same_origin() {
                let initiator = incumbent.as_ref().unwrap_or(&self.page);
                let mut allowed = crate::csp::NavigationInitiator::of(initiator).allows_javascript_url(&resolved);
                if allowed {
                    if let Some(target) = self.popup.page() {
                        if !Rc::ptr_eq(initiator, &target) {
                            allowed = crate::csp::NavigationInitiator::of(&target).allows_javascript_url(&resolved);
                        }
                    }
                }
                if allowed {
                    self.popup.note_navigator(initiator, &resolved);
                    let command = document_pip_command(
                        &self.popup,
                        PopupCommand::OpenNamed {
                            url: resolved,
                            referrer: initiator.client_referrer().map(Into::into),
                            policy: initiator.referrer_policy(),
                            initiator: initiator.navigation_initiator_origin(),
                        },
                    );
                    if command == PopupCommand::Close {
                        self.popup.closed.set(true);
                    }
                    self.page.popup_command(self.popup.clone(), command);
                }
            }
            return Ok(());
        }
        if !self.popup.is_closed() {
            // Connection-Allowlist: the navigation is a connection of the opener's document, as
            // `window.open`'s is; a refused URL leaves the popup where it is.
            if crate::csp::allowlist_refuses_navigation(&self.page, &resolved) {
                return Ok(());
            }
            // HTML "Location-object navigate": the opener's document, the script's, is the source of
            // this navigation, so its URL and policy are the request's referrer (and what
            // `Sec-Fetch-Site` compares the target with): without them the load looked like one the
            // browser started (`Sec-Fetch-Site: none`, no `Referer`).
            // FIXME(net-19): an opener of an opaque origin has no `client_referrer`, so this still
            // reaches the browser as a navigation with no source (`Sec-Fetch-Site: none`, and
            // `Sec-Fetch-User: ?1` as the client derives it from `none`). It should be `cross-site`
            // with no `Sec-Fetch-User`: needs an "initiator is opaque" bit carried through
            // `PopupCommand::OpenNamed`, `PopupAction::Navigate`, `NavigateOpts` and the loader to
            // `Request` (four crates). A placeholder referrer URL would leak into COOP reports.
            // A Picture-in-Picture window closes rather than show another document.
            let nav_doc = incumbent.as_deref().unwrap_or(&self.page);
            let user_activated = nav_doc.window_open_user_gesture()
                || self.popup.page().is_some_and(|p| p.window_open_user_gesture());
            if let Some(target) = self.popup.page() {
                target.set_next_navigation_user_activated(user_activated);
            }
            self.popup.note_navigator(nav_doc, &resolved);
            let command = document_pip_command(
                &self.popup,
                PopupCommand::OpenNamed {
                    url: resolved,
                    referrer: self.page.client_referrer().map(Into::into),
                    policy: self.page.referrer_policy(),
                    initiator: self.page.navigation_initiator_origin(),
                },
            );
            if command == PopupCommand::Close {
                self.popup.closed.set(true);
            }
            self.page.popup_command(self.popup.clone(), command);
        }
        Ok(())
    }

    /// The opener's tuple origin, if it has one.
    fn opener_origin(&self) -> Option<String> {
        crate::storage::document_origin(&self.page)
    }

    /// Whether the opener may reach into the popup: their documents have the same origin, compared
    /// by identity (`PageDom::origin_key`: an opaque origin equals only itself, which an about:blank
    /// document shares with its creator), as postMessage's "/" compares them.
    fn same_origin(&self) -> bool {
        if let Some(page) = self.popup.page() {
            // Same origin-domain AND the same Document-Isolation-Policy: documents of one origin
            // with different isolation are different agent clusters and never reach into each other
            // (matching `frames_same_origin_domain`).
            if (page.document_isolation() != 0) != (self.page.document_isolation() != 0) {
                return false;
            }
            if page.origin_keyed() || self.page.origin_keyed() {
                return page.origin_key() == self.page.origin_key();
            }
            let da = self.page.document_domain();
            let db = page.document_domain();
            return match (da, db) {
                (Some(da), Some(db)) => {
                    let sa = self.page.origin_key();
                    let sb = page.origin_key();
                    let sa = sa.split_once("://").map(|(s, _)| s);
                    let sb = sb.split_once("://").map(|(s, _)| s);
                    sa.is_some() && sa == sb && da == db
                }
                (None, None) => page.origin_key() == self.page.origin_key(),
                _ => false,
            };
        }
        // No document of its own (yet): an unattached initial about:blank popup shares its
        // creator's origin unless sandboxed opaque; otherwise only a tuple origin can be compared.
        let url = self.popup.url.borrow();
        if !self.popup.attached.get()
            && url.split(['?', '#']).next().is_some_and(|b| b.eq_ignore_ascii_case("about:blank"))
        {
            return (self.popup.sandbox.get() & 1) == 0 && !self.page.popups_sandboxed();
        }
        pyro_net::Url::parse(&url).is_ok_and(|u| {
            let origin = u.origin();
            origin.is_tuple() && self.opener_origin() == Some(origin.ascii_serialization())
        })
    }

    /// The popup's current URL: its document's once the page exists,
    /// otherwise what the embedder reported committed (about:blank at first).
    fn url(&self) -> String {
        if let Some(page) = self.popup.page() {
            if let Ok(data) = page.dom.borrow().document_data(page.document()) {
                return data.url.to_string();
            }
        }
        self.popup.url.borrow().clone()
    }

    fn href(&self) -> JsResult<String> {
        if self.same_origin() {
            Ok(self.url())
        } else {
            Err(JsError::dom("SecurityError", "Blocked a read of a cross-origin popup's location."))
        }
    }

    /// The popup's live, same-origin document and its main-world realm.
    fn reachable_page(&self) -> JsResult<Option<(Rc<PageDom>, pyro_js::Realm)>> {
        let Some(page) = self.popup.page() else { return Ok(None) };
        if !self.same_origin() {
            return Err(JsError::dom("SecurityError", "Blocked a frame from accessing a cross-origin frame."));
        }
        Ok(page.main_world_realm().map(|realm| (page, realm)))
    }

    /// A member of the popup's global read whatever its origin, for the
    /// cross-origin readable ones whose value the caller reduces to what
    /// may cross (a number, null or not): never handed out as it is.
    fn forward_any_origin<'s>(&self, s: &Scope<'s>, name: &str) -> JsResult<Option<Value<'s>>> {
        let Some(page) = self.popup.page() else { return Ok(None) };
        let Some(realm) = page.main_world_realm() else { return Ok(None) };
        let Ok(scope) = realm.scope() else { return Ok(None) };
        let value = scope.global().get(name)?;
        Ok(Some(s.rehome(value)))
    }

    /// A Window member of the popup's real global, brought into `s`'s realm.
    fn forward<'s>(&self, s: &Scope<'s>, name: &str) -> JsResult<Option<Value<'s>>> {
        let Some((_, realm)) = self.reachable_page()? else { return Ok(None) };
        let Ok(scope) = realm.scope() else { return Ok(None) };
        let value = scope.global().get(name)?;
        Ok(Some(s.rehome(value)))
    }

    /// helpers.js reports that `property` of the popup's window was reached (`ACCESS_NOTE`).
    fn note_access(&self, property: &str) {
        if !coop_reporting_active() {
            return;
        }
        if let Some(page) = self.popup.page() {
            note_window_access(&page, property);
        }
    }

    /// `popup.fetch(...)`: the popup's own `fetch` once its page exists,
    /// otherwise the opener's (see the module docs).
    fn fetch<'s>(&self, s: &Scope<'s>, a: &Args<'s>) -> JsResult<Value<'s>> {
        let args: Vec<Value<'s>> = a.iter().collect();
        match self.reachable_page()? {
            Some((_, realm)) => {
                let scope = realm.scope()?;
                let fetch = scope.global().get_atom("fetch")?;
                let fetch = fetch.as_object().filter(|f| f.is_function()).ok_or(JsError::ContextDestroyed)?;
                let result = fetch.call(None, &args)?;
                Ok(s.rehome(result))
            }
            None => {
                let fetch = s.global().get_atom("fetch")?;
                let fetch = fetch.as_object().filter(|f| f.is_function()).ok_or(JsError::ContextDestroyed)?;
                fetch.call(None, &args)
            }
        }
    }

    /// `popup.localStorage` / `popup.sessionStorage`.
    fn storage<'s>(&self, s: &Scope<'s>, session: bool) -> JsResult<Value<'s>> {
        if let Some((page, realm)) = self.reachable_page()? {
            let scope = realm.scope()?;
            let value = crate::storage::window_storage(&scope, &page, session)?;
            return Ok(s.rehome(value));
        }
        if !self.same_origin() {
            return Err(JsError::dom("SecurityError", "Blocked a frame from accessing a cross-origin frame."));
        }
        if !session {
            // The same browser context's namespace and the same origin: the
            // very area the popup will use.
            return crate::storage::window_storage(s, &self.page, false);
        }
        // The popup's session area is in the namespace copied at `window.open`.
        // `Storage` wrappers are built for a page's current namespace, so the
        // opener's is swapped for the copy while this one is made: the area
        // (and so the wrapper, keyed by the area) is the popup's own, shared
        // with the page once it exists. A change through this wrapper is
        // attributed to the opener page, so `storage` events reach the
        // opener's other same-origin documents instead of the popup's.
        let previous = self.page.session_storage.replace(self.popup.session.clone());
        let result = crate::storage::window_storage(s, &self.page, true);
        *self.page.session_storage.borrow_mut() = previous;
        result
    }

    /// `popup.postMessage(message, targetOrigin, transfer)`: structured
    /// clone in the opener, delivered as a task in the popup's document.
    fn post_message<'s>(&self, s: &Scope<'s>, a: &Args<'s>) -> JsResult<()> {
        let sender = self.page.origin_key();
        // Matched by origin key: an opaque opener's "/" reaches only a popup of that same opaque
        // origin (its initial about:blank), not one that navigated to another opaque origin.
        let call = crate::window_message::post_message_args(s, a, &sender)?;
        // Clone even when the message will be dropped (errors are reported
        // regardless of the target).
        let message = crate::structured_clone::encode_message(s, call.message, call.options)?;
        crate::window_message::consume_delegated_activation(s, call.delegate.as_deref());
        let Some(page) = self.popup.page() else { return Ok(()) };
        if !call.target_origin.allows(&page.origin_key()) {
            return Ok(());
        }
        deliver_message(&page, message, sender, call.delegate, call.activation);
        Ok(())
    }
}

/// Fires a `message` event with `message` at `page`'s window, as a task.
pub(crate) fn deliver_message(
    page: &Rc<PageDom>,
    message: crate::structured_clone::WireMessage,
    origin: String,
    delegate: Option<String>,
    activation: Option<(bool, bool)>,
) {
    let weak = Rc::downgrade(page);
    page.post_task(Box::new(move || {
        let Some(page) = weak.upgrade() else { return };
        if page.is_disposed() {
            return;
        }
        let (Some(window), Some(realm)) = (page.window_target(), page.main_world_realm()) else { return };
        let Ok(scope) = realm.scope() else { return };
        if delegate.as_deref() == Some("fullscreen") {
            page.grant_delegated_fullscreen();
        }
        // HTML "window post message steps": `source` is the poster's WindowProxy as the popup sees
        // it, i.e. the popup's `window.opener` (null once the opener is gone or was cleared).
        let popup = Rc::downgrade(&page);
        let source: crate::event::MessageSource =
            Rc::new(move |s: &Scope<'_>| match popup.upgrade().and_then(|p| p.hooks()) {
                Some(hooks) => hooks.opener_window(s),
                None => Ok(s.null()),
            });
        crate::message_channel::fire_wire_message_with_activation(
            &scope,
            &page,
            window,
            &message,
            Some(origin),
            Some(source),
            activation,
        );
    }));
}

/// The opener realm's wrapper of `popup` (one per realm, as a WindowProxy).
/// The opener's WindowProxy for `popup`: one object per popup and realm, a
/// proxy (`Scope::window_proxy`) over the stand-in (`PopupWindow`, never
/// handed to page code) that follows HTML's WindowProxy internal methods:
/// same origin, every property operation goes to the popup's global;
/// cross origin, only CrossOriginProperties are there and anything else
/// throws SecurityError; while the popup has no page, the stand-in's
/// members and the proxy's own expandos answer.
pub(crate) fn wrap_popup<'s>(s: &Scope<'s>, page: &Rc<PageDom>, popup: &Rc<PopupState>) -> JsResult<Value<'s>> {
    let key = pyro_js::IdentityKey(page.id() | (1 << 54), Rc::as_ptr(popup) as u64);
    let stand_in = match s.lookup_identity(key) {
        Some(o) => o,
        None => s.wrap::<PopupWindow>(PopupData::new(page, popup.clone()), Some(key))?,
    };
    if let Some(proxy) = s.get_hidden(stand_in, PROXY)? {
        return Ok(proxy);
    }
    let data = PopupData::new(page, popup.clone());
    let target = s.function("", move |s, _, _| match data.reachable_page() {
        Ok(Some((_, realm))) if !realm.is_disposed() => match realm.scope() {
            Ok(scope) => Ok(s.rehome(scope.global().value())),
            Err(_) => Ok(s.null()),
        },
        Ok(_) => {
            if let Some(p) = data.popup.lingering_page().filter(|p| p.origin_key() == data.page.origin_key()) {
                if let Some(realm) = p.main_world_realm() {
                    if let Ok(scope) = realm.scope() {
                        return Ok(s.rehome(scope.global().value()));
                    }
                }
            }
            Ok(s.null())
        }
        // Cross origin: the popup's origin, which what is handed out is kept by.
        Err(_) => {
            // By origin key: two different opaque origins keep different objects.
            let origin = data.popup.page().map(|p| p.origin_key());
            Ok(s.string(origin.as_deref().unwrap_or("null")))
        }
    })?;
    let children = PopupData::new(page, popup.clone());
    let child = s.function("", move |s, _, a| {
        let key = a.get(0).to_string()?;
        let Some(page) = children.popup.page() else { return Ok(s.undefined()) };
        Ok(page.hooks().map(|h| h.foreign_child_window(s, &key)).transpose()?.flatten().unwrap_or_else(|| s.undefined()))
    })?;
    let deny = s.function("", |_s, _, a| {
        let name = a.get(0).to_string().unwrap_or_default();
        Err(JsError::dom(
            "SecurityError",
            format!("Blocked a frame from accessing property \"{name}\" of a cross-origin window."),
        ))
    })?;
    let proxy = s.window_proxy(stand_in, target, child, deny)?;
    // The stand-in, kept alive by the proxy's handler, keeps the proxy: the
    // same object for every `window.open` of this popup.
    s.set_hidden(stand_in, PROXY, proxy.value())?;
    Ok(proxy.value())
}

/// The WindowProxy `opener`'s realm `s` has for the popup whose current
/// document is `popup_page` (a child window's `parent` or `top`, seen from
/// the opener), if `opener` opened it.
pub fn popup_window_proxy<'s>(s: &Scope<'s>, opener: &Rc<PageDom>, popup_page: &Rc<PageDom>) -> JsResult<Option<Value<'s>>> {
    let popup = opener.popups.borrow().iter().find(|(_, p)| p.page().is_some_and(|q| Rc::ptr_eq(&q, popup_page))).map(|(_, p)| p.clone());
    popup.map(|popup| wrap_popup(s, opener, &popup)).transpose()
}

/// The stand-in's hidden reference to its WindowProxy.
const PROXY: &str = "lpWindowProxy";

/// The object `window.open` returns. Not exposed on the global.
pub struct PopupWindow;
impl JsClass for PopupWindow {
    const NAME: &'static str = "PopupWindow";
    type Data = PopupData;
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.not_exposed();
        def.getter("closed", |s, d| Ok(s.boolean(d.popup.is_closed())));
        def.method("close", 0, |s, d, _a| {
            // `closed` reads true from here on, before the page is gone.
            // A popup in another browsing context group is a closed window to its former opener.
            if !d.popup.severed.get() && !d.popup.closed.replace(true) {
                if let Some(popup_page) = d.popup.page() {
                    if !popup_page.is_window_closed() {
                        crate::lifecycle::before_unload(&popup_page);
                        popup_page.set_window_closed(true);
                    }
                }
                d.page.popup_command(d.popup.clone(), PopupCommand::Close);
            }
            Ok(s.undefined())
        });
        // Headless pages have no window focus to move between them.
        def.method("focus", 0, |s, _d, _a| Ok(s.undefined()));
        def.method("blur", 0, |s, _d, _a| Ok(s.undefined()));
        def.accessor(
            "location",
            |s, d| {
                // Keyed by the shared state, which the wrapper keeps alive.
                let key = pyro_js::IdentityKey(d.page.id() | (1 << 53), Rc::as_ptr(&d.popup) as u64);
                Ok(s.wrap::<PopupLocation>(d.clone(), Some(key))?.value())
            },
            |_s, d, v| d.navigate(&v.to_string()?),
        );
        for name in ["window", "self", "frames", "globalThis"] {
            def.getter(name, |s, d| wrap_popup(s, &d.page, &d.popup));
        }
        // A discarded popup has no browsing context: no parent, no top.
        for name in ["top", "parent"] {
            def.getter(name, |s, d| if d.popup.is_discarded() { Ok(s.null()) } else { wrap_popup(s, &d.page, &d.popup) });
        }
        // Preserve BarProp identity after a popup is closed and discarded (visible becomes false).
        macro_rules! popup_bar_prop {
            ($name:literal, $idx:expr) => {
                def.getter($name, |s, d| {
                    if let Some(props) = d.popup.bar_props.borrow().as_ref() {
                        if let Some(prop) = props.borrow().get($idx).and_then(|p| p.as_ref()) {
                            return Ok(s.rehome(prop.get(s)));
                        }
                    }
                    Ok(s.undefined())
                });
            };
        }
        popup_bar_prop!("locationbar", 0);
        popup_bar_prop!("menubar", 1);
        popup_bar_prop!("personalbar", 2);
        popup_bar_prop!("scrollbars", 3);
        popup_bar_prop!("statusbar", 4);
        popup_bar_prop!("toolbar", 5);
        // [Replaceable]: `popup.opener = null` (a common way to cut the
        // popup off from its opener before navigating it) must not throw in
        // strict code, and the popup's `opener` reads null from then on.
        def.accessor(
            "opener",
            |s, d| {
                if d.popup.opener_cleared.get() || d.popup.severed.get() || d.popup.is_discarded() {
                    return Ok(s.null());
                }
                // Cross origin (readable there): the popup's opener is this
                // window unless the popup cut it off.
                if d.reachable_page().is_ok() {
                    return Ok(d.forward(s, "opener")?.unwrap_or_else(|| s.global().value()));
                }
                let cut_off = d.forward_any_origin(s, "opener")?.is_some_and(|v| v.is_null());
                Ok(if cut_off { s.null() } else { s.global().value() })
            },
            |_s, d, v| {
                // Checked before any state changes (the proxy refuses a
                // cross-origin write before it gets here).
                if d.popup.is_discarded() || d.popup.is_closed() {
                    if v.is_null() {
                        d.popup.opener_cleared.set(true);
                    }
                    return Ok(());
                }
                let reachable = d.reachable_page()?;
                if v.is_null() {
                    d.popup.opener_cleared.set(true);
                }
                if let Some((_, realm)) = reachable {
                    if let Ok(scope) = realm.scope() {
                        let _ = scope.global().set("opener", scope.rehome(v));
                    }
                }
                Ok(())
            },
        );
        // Cross origin too (CrossOriginProperties): a number of the popup's.
        def.getter("length", |s, d| {
            let length = match d.reachable_page() {
                Ok(_) => d.forward(s, "length")?,
                Err(_) => d.forward_any_origin(s, "length")?.map(|v| s.number(v.to_number().unwrap_or(0.0))),
            };
            Ok(length.unwrap_or_else(|| s.number(0.0)))
        });
        def.getter("name", |s, d| {
            // A popup that left the group lost its browsing context name.
            if d.popup.severed.get() {
                return Ok(s.string(""));
            }
            Ok(d.forward(s, "name")?.unwrap_or_else(|| s.string(&d.popup.name)))
        });
        def.getter("document", |s, d| Ok(d.forward(s, "document")?.unwrap_or_else(|| s.undefined())));
        def.getter("localStorage", |s, d| d.storage(s, false));
        def.getter("sessionStorage", |s, d| d.storage(s, true));
        def.method("fetch", 1, |s, d, a| d.fetch(s, &a));
        def.method("postMessage", 1, |s, d, a| {
            d.post_message(s, &a)?;
            Ok(s.undefined())
        });
        // Everything else reads through to the popup's global once it exists
        // (the WindowProxy, `wrap_popup`, does the rest).
        def.named(false, |s, d, name| {
            if let Some(property) = name.strip_prefix(ACCESS_NOTE) {
                d.note_access(property);
                return Ok(None);
            }
            d.forward(s, name)
        });
    }
}

/// `popup.location`.
pub struct PopupLocation;
impl JsClass for PopupLocation {
    const NAME: &'static str = "PopupLocation";
    type Data = PopupData;
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.not_exposed();
        def.accessor("href", |s, d| Ok(s.string(&d.href()?)), |_s, d, v| d.navigate(&v.to_string()?));
        def.method("assign", 1, |s, d, a| navigate_arg(s, d, a.get(0)));
        def.method("replace", 1, |s, d, a| navigate_arg(s, d, a.get(0)));
        def.method("toString", 0, |s, d, _a| Ok(s.string(&d.href()?)));
    }
}

fn navigate_arg<'s>(s: &Scope<'s>, d: &PopupData, url: Value<'s>) -> JsResult<Value<'s>> {
    d.navigate(&url.to_string()?)?;
    Ok(s.undefined())
}

pub(crate) fn register(engine: &pyro_js::Engine) {
    engine.register::<PopupWindow>();
    engine.register::<PopupLocation>();
}

/// Document Picture-in-Picture (https://wicg.github.io/document-picture-in-picture/) "open a window": a new
/// top-level popup that keeps `page` as its opener, with its initial about:blank document in the opener's
/// compatibility mode (quirks or not, as the spec copies it) and marked as a Picture-in-Picture window
/// ([`PageDom::link_document_pip`]: no fullscreen, activation shared with its opener, closed by a navigation
/// of itself or of its opener). A headless browser has no window system: like any popup it is a page of the
/// browser context whose size is the requested one. Returns the opener's WindowProxy for it.
pub(crate) fn open_document_pip<'s>(s: &Scope<'s>, page: &Rc<PageDom>, width: u32, height: u32) -> JsResult<Value<'s>> {
    // A sandbox without `allow-popups` has no auxiliary browsing contexts to give, and a window with no
    // opener (a credentialless document's, or one Cross-Origin-Opener-Policy forces `noopener` on) is not
    // a Picture-in-Picture window of this one: `window.open`'s checks, stricter (it fails).
    if page.popups_sandboxed() || page.is_credentialless() || page.hooks().is_some_and(|h| h.coop_forces_noopener()) {
        return Err(JsError::dom("NotAllowedError", "Failed to open the Picture-in-Picture window."));
    }
    let features = crate::window_features::WindowFeatures::parse(&if width > 0 && height > 0 {
        format!("popup,width={width},height={height}")
    } else {
        "popup".to_owned()
    });
    let (ticket, popup) = PopupTicket::new(String::new(), crate::window::copy_session_storage(s, page));
    popup.document_pip.set(true);
    page.navigate(crate::page::NavigationRequest {
        url: "about:blank".to_owned(),
        target: Some("_blank".to_owned()),
        method: "GET".into(),
        body: None,
        content_type: None,
        opener: true,
        popup: Some(ticket),
        window_features: features,
        referrer_policy: None,
        source: None,
        form_entries: None,
        replace: false,
        user_initiated: false,
        creator_base_url: None,
    });
    // The embedder made the popup's initial document while handling the request (HTML creates it
    // synchronously): without it nothing opened.
    let Some(pip) = popup.page() else {
        return Err(JsError::dom("NotAllowedError", "Failed to open the Picture-in-Picture window."));
    };
    PageDom::link_document_pip(page, &pip);
    // "Copy the opener's document mode".
    let mode = page.dom.borrow().document_data(page.document()).ok().map(|d| d.quirks);
    if let Some(mode) = mode {
        let doc = pip.document();
        let _ = pip.dom.borrow_mut().set_quirks_mode(doc, mode);
    }
    {
        let mut popups = page.popups.borrow_mut();
        // (The windows this document had open before are closed: forget them.)
        popups.retain(|(_, p)| !(p.document_pip.get() && p.is_closed()));
        popups.push((String::new(), popup.clone()));
    }
    wrap_popup(s, page, &popup)
}

/// The Document Picture-in-Picture windows `top` opened that are still open (their current documents).
pub fn document_pip_pages(top: &PageDom) -> Vec<Rc<PageDom>> {
    if top.popups.borrow().is_empty() {
        return Vec::new();
    }
    top.popups.borrow().iter().filter(|(_, p)| p.document_pip.get() && !p.is_closed()).filter_map(|(_, p)| p.page()).collect()
}

/// A document going away (its frame navigated, or was closed) takes the Picture-in-Picture windows it
/// opened with it ("close on destroy" and "close on navigate" of the opener).
pub(crate) fn close_document_pips(page: &PageDom) {
    if page.popups.borrow().is_empty() {
        return;
    }
    let open: Vec<Rc<PopupState>> =
        page.popups.borrow().iter().filter(|(_, p)| p.document_pip.get() && !p.is_closed()).map(|(_, p)| p.clone()).collect();
    for popup in open {
        if !popup.closed.replace(true) {
            // Its own page closes it (the opener's page may be going away: a command through it could be
            // dropped); without a page yet, the opener's command does.
            match popup.page() {
                Some(pip) => pip.close_window(),
                None => page.popup_command(popup, PopupCommand::Close),
            }
        }
    }
}

/// The document of a Picture-in-Picture window went away (the window navigated to another document, by any
/// route: the opener's `location`, its own script, a link): the window closes ("close on navigate").
/// A close the opener asked for has marked the popup closed already.
pub(crate) fn document_pip_left(page: &PageDom) {
    let Some(opener) = page.document_pip_opener() else { return };
    // Only the opener's current window: an older one that a new request replaced goes away on its own.
    if !opener.pip_peer.borrow().upgrade().is_some_and(|current| std::ptr::eq(&*current, page)) {
        return;
    }
    let open: Vec<Rc<PopupState>> =
        opener.popups.borrow().iter().filter(|(_, p)| p.document_pip.get() && !p.is_closed()).map(|(_, p)| p.clone()).collect();
    for popup in open {
        if !popup.closed.replace(true) {
            opener.popup_command(popup, PopupCommand::Close);
        }
    }
}

/// What the opener's command to a Document Picture-in-Picture window comes to: the window closes when asked
/// to navigate to another document ("close on navigate"); a same-document (fragment) navigation stays.
pub(crate) fn document_pip_command(popup: &PopupState, command: PopupCommand) -> PopupCommand {
    if !popup.document_pip.get() {
        return command;
    }
    let target = match &command {
        PopupCommand::Navigate(url) | PopupCommand::OpenNamed { url, .. } => url.clone(),
        PopupCommand::Close => return command,
    };
    let current = match popup.page() {
        Some(page) => {
            let url = page.dom.borrow().document_data(page.document()).map(|d| d.url.to_string()).unwrap_or_default();
            url
        }
        None => popup.url.borrow().clone(),
    };
    let without_fragment = |url: &str| url.split('#').next().unwrap_or(url).to_owned();
    if without_fragment(&target) == without_fragment(&current) {
        command
    } else {
        PopupCommand::Close
    }
}

/// Searches `page`'s open popups (and transitively popups they opened in the same browsing context group)
/// for one whose current `window.name` (or initial `window.open` name before a script changes it) is `name`.
/// Returns `(owner, popup)` where `owner` is the document that opened `popup`.
pub(crate) fn find_named_popup(page: &Rc<PageDom>, name: &str) -> Option<(Rc<PageDom>, Rc<PopupState>)> {
    let mut visited = vec![page.id()];
    let mut queue = std::collections::VecDeque::from([page.clone()]);
    if let Some(hooks) = page.hooks() {
        for peer in hooks.browsing_context_group_pages() {
            if !visited.contains(&peer.id()) {
                visited.push(peer.id());
                queue.push_back(peer);
            }
        }
    }
    while let Some(current) = queue.pop_front() {
        let entries: Vec<(String, Rc<PopupState>)> = current.popups.borrow().clone();
        for (initial_name, popup) in entries {
            if popup.is_closed() {
                continue;
            }
            let child_page = popup.page();
            let matches = match &child_page {
                Some(p) => {
                    let cur = p.window_name();
                    cur == name || (cur.is_empty() && initial_name == name)
                }
                None => initial_name == name,
            };
            if matches {
                return Some((current, popup));
            }
            if let Some(child) = child_page {
                if !visited.contains(&child.id()) {
                    visited.push(child.id());
                    queue.push_back(child);
                }
            }
        }
    }
    None
}

/// Returns the active document of an open popup matching `name` reachable from `page`.
pub fn named_popup_page(page: &Rc<PageDom>, name: &str) -> Option<Rc<PageDom>> {
    find_named_popup(page, name).and_then(|(_, popup)| popup.page())
}

/// A link or form of `page` targeting window name `name` (HTML "rules for choosing a navigable":
/// an existing navigable of that name), when `page` (or a popup it opened) has an open popup of
/// that name: that popup navigates to `url`, as `window.open` with the same name does. False when
/// there is none, and the caller opens a new window.
pub fn navigate_named_popup(page: &Rc<PageDom>, name: &str, url: &str, user_activated: bool) -> bool {
    let Some((owner, popup)) = find_named_popup(page, name) else { return false };
    // Connection-Allowlist: the link's navigation is a connection of this document; a refused one
    // leaves the popup where it is (and opens no other window).
    if crate::csp::allowlist_refuses_navigation(page, url) {
        return true;
    }
    if let Some(target) = popup.page() {
        target.set_next_navigation_user_activated(user_activated);
    }
    popup.note_navigator(page, url);
    owner.popup_command(
        popup,
        PopupCommand::OpenNamed {
            url: url.to_owned(),
            referrer: page.client_referrer().map(Into::into),
            policy: page.referrer_policy(),
            initiator: page.navigation_initiator_origin(),
        },
    );
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_in_picture_window_closes_instead_of_navigating() {
        let (_ticket, popup) = PopupTicket::new(String::new(), Default::default());
        let to = |url: &str| PopupCommand::Navigate(url.to_owned());
        // An ordinary popup navigates.
        assert_eq!(document_pip_command(&popup, to("http://a.test/x")), to("http://a.test/x"));
        popup.document_pip.set(true);
        // A Picture-in-Picture window (still on its initial about:blank) closes for another document...
        assert_eq!(document_pip_command(&popup, to("http://a.test/x")), PopupCommand::Close);
        // ...but not for a fragment of its own, and a close stays a close.
        assert_eq!(document_pip_command(&popup, to("about:blank#frag")), to("about:blank#frag"));
        assert_eq!(document_pip_command(&popup, PopupCommand::Close), PopupCommand::Close);
    }
}
