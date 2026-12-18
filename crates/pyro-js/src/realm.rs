//! Realms (JavaScript global environments) and the `Scope` handle used to work
//! inside one.
//!
//! A realm is one `JSGlobalContext` in the engine's context group. A page
//! frame has a main-world realm plus optional isolated worlds (e.g. the
//! Playwright utility world); they share the DOM but have distinct globals and
//! wrapper objects (per-realm identity maps).

use crate::class::{self, ClassId, Header, JsClass, Kind};
use crate::engine::{ConsoleLevel, EngineInner};
use crate::error::{JsError, JsException, JsResult};
use crate::persistent::Persistent;
use crate::string::JsString;
use crate::value::{check, Args, Object, Value};
use pyro_jsc_sys as sys;
use std::any::{Any, TypeId};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::os::raw::c_void;
use std::ptr;
use std::rc::{Rc, Weak};

/// Stable identifier of a realm within its engine (CDP `executionContextId`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RealmId(pub u32);

/// Key identifying the native object behind a wrapper, so the same object is
/// always exposed as the same JS object within a realm (e.g. document pointer
/// and node id).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct IdentityKey(pub u64, pub u64);

impl IdentityKey {
    /// Not a key: asks [`Scope::wrap`] for a wrapper its owner keeps track of
    /// itself ([`WrapperRef`]), outside the realm's identity map. The owner
    /// holds the reference where it keeps the thing wrapped (a DOM node's
    /// slot), so finding the wrapper again is a load, and decides how long
    /// the wrapper lives with [`WrapperRef::set_kept`] instead of a table of
    /// protected values. Needs the patched JavaScriptCore
    /// ([`Scope::owned_wrappers`]).
    pub const OWNED: IdentityKey = IdentityKey(u64::MAX, 0);
    /// [`IdentityKey::OWNED`], kept alive from the start.
    pub const OWNED_KEPT: IdentityKey = IdentityKey(u64::MAX, 1);

    fn is_owned(self) -> bool {
        self.0 == u64::MAX && self.1 <= 1
    }
}

/// A wrapper made with [`IdentityKey::OWNED`], as its owner holds it. Valid
/// until the wrapper's payload (its `Data`) is dropped: the owner forgets the
/// reference in that `Drop`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WrapperRef(usize);

impl WrapperRef {
    pub fn to_raw(self) -> usize {
        self.0
    }

    /// # Safety
    /// `raw` came from [`WrapperRef::to_raw`] (zero is no reference).
    pub unsafe fn from_raw(raw: usize) -> Option<WrapperRef> {
        (raw != 0).then_some(WrapperRef(raw))
    }

    /// Keeps the wrapper alive (or lets the collector decide again). The
    /// collector reads this while marking; a wrapper whose owner stopped
    /// keeping it dies at a later collection if nothing else reaches it.
    ///
    /// # Safety
    /// The wrapper's payload has not been dropped.
    pub unsafe fn set_kept(self, keep: bool) {
        let h = self.0 as *mut Header;
        unsafe { (*h).flags[Header::KEEP].store(u8::from(keep), std::sync::atomic::Ordering::Relaxed) };
    }

    /// # Safety
    /// The wrapper's payload has not been dropped.
    pub unsafe fn is_kept(self) -> bool {
        let h = self.0 as *mut Header;
        unsafe { (*h).flags[Header::KEEP].load(std::sync::atomic::Ordering::Relaxed) != 0 }
    }
}

#[derive(Debug, Clone, Default)]
pub struct RealmOptions {
    /// Debug/world name (`""` for the main world).
    pub name: String,
    /// Host class whose instance is the global object (e.g. `Window`). The
    /// global's payload is set with [`Realm::set_global_data`].
    pub global_class: Option<ClassId>,
    /// Origin used to resolve root-relative module specifiers, which JSC maps
    /// to `file:///…` (e.g. `http://127.0.0.1:8080`).
    pub origin: Option<String>,
}

/// A worklet's module map, by module URL (a failed module leaves it). Shared by every graph of the
/// worklet.
pub type WorkletModuleMap = Rc<RefCell<std::collections::HashMap<String, WorkletModule>>>;

/// A module of a [`WorkletModuleMap`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkletModule {
    /// Its source was handed to the worklet's realm (its own imports may still be loading); false
    /// while it is being fetched.
    pub fetched: bool,
    /// The graph that fetched it (`ModuleFetcher::for_worklet_graph`'s `graph`).
    pub graph: u64,
}

/// Receives ES module fetch requests from a realm (`import`, `import()`).
pub trait ModuleFetcher {
    /// Fetch `url` (absolute) and complete `request`, now or later on the loop.
    fn fetch(&self, realm: &Realm, url: String, request: ModuleRequest);

    /// The document base URL, which specifiers resolve against when their
    /// script has no URL of its own (CDP evaluate, init scripts).
    fn document_base_url(&self, _realm: &Realm) -> Option<String> {
        None
    }

    /// Calls `then` once none of this fetcher's fetches is in flight: now
    /// when none is, else when the last one has been completed. A fetcher
    /// that completes every request within `fetch` is always idle.
    fn when_idle(&self, then: Box<dyn FnOnce()>) {
        then();
    }

    /// Whether a fetch of this fetcher is in flight.
    fn busy(&self) -> bool {
        false
    }

    /// Monotonic count of network/fetch failures observed by this fetcher.
    fn failed_fetches(&self) -> u64 {
        0
    }

    /// A fetcher for a worklet's module graph ("fetch a worklet script graph"): every module of the
    /// graph is fetched with `credentials` ("omit", "same-origin" or "include"), outside the
    /// document's module map, and recorded in the worklet's module map `modules` as fetched by graph
    /// `graph`. `None`: this fetcher cannot make one.
    fn for_worklet_graph(
        &self,
        _credentials: &str,
        _referrer_policy: Option<&str>,
        _modules: WorkletModuleMap,
        _graph: u64,
    ) -> Option<Rc<dyn ModuleFetcher>> {
        None
    }
}

/// The `type` import attribute of a module request (HTML "module type").
/// Engines without import-attribute support report every request as
/// [`ModuleType::JavaScript`] ([`crate::Capabilities::typed_modules`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ModuleType {
    /// No `type` attribute: a JavaScript module script.
    JavaScript,
    /// `with { type: "json" }`: resolve with [`ModuleRequest::resolve_json`].
    Json,
    /// `with { type: "css" }`: resolve with [`ModuleRequest::resolve_object`]
    /// (a `CSSStyleSheet`).
    Css,
    /// `with { type: "text" }`: a module whose only export is the decoded string.
    Text,
    /// A type JavaScriptCore parses but HTML does not allow here
    /// (`"webassembly"`): reject it with a TypeError.
    Unsupported,
}

impl ModuleType {
    fn from_raw(raw: std::os::raw::c_int) -> ModuleType {
        match raw {
            sys::modules::MODULE_TYPE_JAVASCRIPT => ModuleType::JavaScript,
            sys::modules::MODULE_TYPE_JSON => ModuleType::Json,
            sys::modules::MODULE_TYPE_CSS => ModuleType::Css,
            sys::modules::MODULE_TYPE_TEXT => ModuleType::Text,
            _ => ModuleType::Unsupported,
        }
    }
}

/// A pending module fetch; complete exactly once (drop = reject).
pub struct ModuleRequest {
    url: String,
    ty: ModuleType,
    /// The identifier JSC requested (module registry key); differs from `url`
    /// for root-relative specifiers remapped from `file://`.
    key: String,
    /// The URL of the module's source: its `import.meta.url`, stack frames
    /// and dynamic `import()` referrer. `key`, except for an inline module
    /// script, whose identity is no URL ([`Scope::inline_module_identity`]).
    source_url: String,
    /// The registry key of the module whose import requested this one, or
    /// the source URL of the script whose `import()` did (patch 0039; `None`
    /// without it and for a top-level load).
    referrer: Option<String>,
    realm: std::rc::Weak<RealmInner>,
    resolve: Persistent,
    reject: Persistent,
    done: bool,
}

// JavaScriptCore's module SPI creates an empty import.meta object. Initialize
// the canonical module key before evaluating source so user code sees its URL.
pub(crate) fn module_source_with_url(source: &str, url: &str) -> String {
    let mut text = module_prefix(url);
    text.push_str(source);
    text
}

/// What [`module_source_with_url`] puts before the source.
pub(crate) fn module_prefix(url: &str) -> String {
    if url.bytes().all(|b| (0x20..0x7f).contains(&b) && b != b'"' && b != b'\\') {
        let mut out = String::with_capacity("import.meta.url = \"\";\n".len() + url.len());
        out.push_str("import.meta.url = \"");
        out.push_str(url);
        out.push_str("\";\n");
        return out;
    }
    let url = serde_json::to_string(url)
        .expect("a URL string is serializable")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    format!("import.meta.url = {url};\n")
}

/// An inline module's text placed `lines` lines down, as the engine numbers a module's lines from
/// 1 and the embedder wants them at the script's document line: `lines` newlines come first, the
/// first of them behind a marker that says how many, so that a tool showing the script's text
/// ([`inline_module_padding`]) leaves them out: the page's source is the script's own text.
pub fn pad_inline_module(text: &str, lines: usize) -> String {
    if lines == 0 {
        return text.to_owned();
    }
    let marker = format!("{INLINE_MODULE_PADDING}{lines}*/");
    let mut out = String::with_capacity(marker.len() + lines + text.len());
    out.push_str(&marker);
    out.extend(std::iter::repeat('\n').take(lines));
    out.push_str(text);
    out
}

const INLINE_MODULE_PADDING: &str = "/*pyro-pad:";

/// The length in bytes (= UTF-16 units: all ASCII) of what [`pad_inline_module`] put before the
/// script's own text; 0 when `text` has no such padding.
pub fn inline_module_padding(text: &str) -> usize {
    let Some(rest) = text.strip_prefix(INLINE_MODULE_PADDING) else { return 0 };
    let Some((count, after)) = rest.split_once("*/") else { return 0 };
    let Ok(lines) = count.parse::<usize>() else { return 0 };
    if lines == 0 || !after.as_bytes().iter().take(lines).all(|b| *b == b'\n') || after.len() < lines {
        return 0;
    }
    INLINE_MODULE_PADDING.len() + count.len() + 2 + lines
}

impl ModuleRequest {
    pub fn url(&self) -> &str {
        &self.url
    }

    /// The request's `type` import attribute.
    pub fn module_type(&self) -> ModuleType {
        self.ty
    }

    /// The referring script: the registry key of the module whose static
    /// import requested this module (an inline module script's identity,
    /// [`Scope::inline_module_identity`]), or the source URL of the script
    /// whose `import()` did. `None` for a top-level load, and on an engine
    /// that does not report it (patch 0039).
    pub fn referrer_key(&self) -> Option<&str> {
        self.referrer.as_deref()
    }

    /// The referring script's base URL, the fetch's referrer (HTML "fetch the
    /// descendants of a module script", "HostLoadImportedModule"): an inline
    /// module script's registered base URL, else [`ModuleRequest::referrer_key`].
    pub fn referrer_url(&self) -> Option<String> {
        let key = self.referrer.as_deref()?;
        let realm = self.realm.upgrade()?;
        let base = realm.inline_module_bases.borrow().get(key).cloned();
        Some(base.unwrap_or_else(|| key.to_owned()))
    }

    /// Provides module source text (a [`ModuleType::JavaScript`] request).
    pub fn resolve(self, scope: &Scope<'_>, source: &str) -> JsResult<()> {
        use crate::bytecode_cache::{Find, SourceKind};
        let prefix = module_prefix(&self.source_url);
        if let Some(cache) = scope.realm.engine.bytecode_cache_for(prefix.len() + source.len()) {
            match cache.find(SourceKind::Module, &self.key, &[&prefix, source]) {
                Find::Hit(key, entry) => return self.resolve_cached(scope, &cache, key, &entry),
                Find::Miss(key) => {
                    let text = prefix + source;
                    let url = self.key.clone();
                    let result = self.resolve_source(scope, &text, sys::modules::MODULE_TYPE_JAVASCRIPT);
                    cache.submit(scope.ctx, key, SourceKind::Module, &url, move || text);
                    return result;
                }
                Find::Skip => {}
            }
        }
        self.resolve_source(scope, &(prefix + source), sys::modules::MODULE_TYPE_JAVASCRIPT)
    }

    /// [`ModuleRequest::resolve`] with the source's entry in the bytecode
    /// cache: the text is the entry's mapping, and the module's record and
    /// code are read from the entry instead of being parsed and compiled.
    fn resolve_cached(
        mut self,
        scope: &Scope<'_>,
        cache: &crate::BytecodeCache,
        key: crate::bytecode_cache::Key,
        entry: &std::sync::Arc<crate::bytecode_cache::store::Entry>,
    ) -> JsResult<()> {
        self.done = true;
        let ctx = scope.realm.global_ctx()?;
        // The engine itself has what it precompiled from the entry.
        let precompiled = scope.realm.engine.precompiled_from_cache.borrow().contains(&key);
        let url = JsString::new(&self.source_url);
        let cached = crate::bytecode_cache::CachedSource::new(entry, !precompiled);
        let mut exc: sys::JSValueRef = ptr::null();
        // SAFETY: a live context of this thread; `cached` is given to this
        // one call, which releases its text.
        let script = unsafe { (cache.spi().module_source)(ctx, &cached.raw, url.as_raw(), &mut exc) };
        if script.is_null() {
            // SAFETY: `exc` is the exception of the call above, or null.
            let message = if exc.is_null() { ptr::null_mut() } else { unsafe { sys::JSValueToStringCopy(ctx, exc, ptr::null_mut()) } };
            let msg = if message.is_null() {
                "module creation failed".to_string()
            } else {
                unsafe { JsString::from_raw_owned(message) }.to_string()
            };
            let e = JsError::Type(msg.into()).to_value(scope);
            return self.reject.get(scope).as_object().expect("reject fn").call(None, &[e]).map(|_| ());
        }
        let script = unsafe { Value::from_raw(scope.ctx, script) };
        self.resolve.get(scope).as_object().expect("resolve fn").call(None, &[script]).map(|_| ())
    }

    /// Provides the text of a [`ModuleType::Json`] request; the module's
    /// `default` export is `JSON.parse(text)`, and text that is not JSON
    /// fails the import with a SyntaxError.
    pub fn resolve_json(self, scope: &Scope<'_>, text: &str) -> JsResult<()> {
        // HTML "creating a JSON module script": text that does not parse is the script's parse
        // error, located at the module (its own URL, not the importer's, is the report's filename).
        let parse_error = scope
            .realm
            .cached_helper(scope, "jsonModuleError")
            .and_then(|f| f.call(None, &[scope.string(text), scope.string(&self.url)]))
            .ok()
            .filter(|e| !e.is_undefined());
        if let Some(error) = parse_error {
            let mut this = self;
            this.done = true;
            return this.reject.get(scope).as_object().expect("reject fn").call(None, &[error]).map(|_| ());
        }
        self.resolve_source(scope, text, sys::modules::MODULE_TYPE_JSON)
    }

    /// Supplies a text module through the pinned JSC typed resolver. Its
    /// module map already keys the entry by (URL, Text), but its C API
    /// accepts only JavaScript and JSON source providers. Encode the data
    /// as one quoted string literal in a module with only a default export.
    pub fn resolve_text(self, scope: &Scope<'_>, text: &str) -> JsResult<()> {
        let mut source = b"export default ".to_vec();
        serde_json::to_writer(&mut source, text).expect("encoding a string into a Vec is infallible");
        source.push(b';');
        let module = std::str::from_utf8(&source).expect("serialized JSON is UTF-8");
        self.resolve_source(scope, module, sys::modules::MODULE_TYPE_JAVASCRIPT)
    }

    /// Provides the `default` export of a [`ModuleType::Css`] request (the
    /// module's `CSSStyleSheet`).
    pub fn resolve_object(mut self, scope: &Scope<'_>, value: Object<'_>) -> JsResult<()> {
        self.done = true;
        let f = self.resolve.get(scope).as_object().expect("resolve fn");
        crate::engine::timed_settle(scope.ctx, false, || f.call(None, &[value.value()]).map(|_| ()))
    }

    fn resolve_source(mut self, scope: &Scope<'_>, source: &str, module_type: std::os::raw::c_int) -> JsResult<()> {
        self.done = true;
        let mut err: sys::JSStringRef = ptr::null();
        let script = unsafe {
            sys::modules::pyro_jsc_module_script_create(
                scope.realm.global_ctx()?,
                source.as_ptr().cast(),
                source.len(),
                self.source_url.as_ptr().cast(),
                self.source_url.len(),
                module_type,
                &mut err,
            )
        };
        if script.is_null() {
            let msg = if err.is_null() {
                "module creation failed".to_string()
            } else {
                unsafe { JsString::from_raw_owned(err) }.to_string()
            };
            let e = JsError::Type(msg.into()).to_value(scope);
            let f = self.reject.get(scope).as_object().expect("reject fn");
            return crate::engine::timed_settle(scope.ctx, true, || f.call(None, &[e]).map(|_| ()));
        }
        let script = unsafe { Value::from_raw(scope.ctx, script) };
        let f = self.resolve.get(scope).as_object().expect("resolve fn");
        crate::engine::timed_settle(scope.ctx, false, || f.call(None, &[script]).map(|_| ()))
    }

    /// Fails the import with `error` (e.g. network error, MIME mismatch).
    pub fn reject(mut self, scope: &Scope<'_>, error: &JsError) -> JsResult<()> {
        self.done = true;
        let e = error.to_value(scope);
        let f = self.reject.get(scope).as_object().expect("reject fn");
        crate::engine::timed_settle(scope.ctx, true, || f.call(None, &[e]).map(|_| ()))
    }
}

impl Drop for ModuleRequest {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        // Dropped without completion: reject so the import promise cannot hang.
        let Some(realm) = self.realm.upgrade() else { return };
        let Ok(ctx) = realm.global_ctx() else { return };
        let scope = Scope::new(ctx as sys::JSContextRef, &realm);
        let e = JsError::Type(format!("Failed to fetch dynamically imported module: {}", self.url).into()).to_value(&scope);
        if let Some(f) = self.reject.get(&scope).as_object() {
            let _ = crate::engine::timed_settle(scope.ctx, true, || f.call(None, &[e]));
        }
    }
}

/// Owner-thread scheduling callback run after a native binding returns.
/// See [`Realm::set_native_callback_hook`] for borrowing and reentrancy rules.
pub type NativeCallbackHook = Rc<dyn for<'s> Fn(&Scope<'s>)>;

/// Browser notification for a rejected promise; true cancels default reporting.
pub type UnhandledRejectionHandler = for<'s> fn(&Scope<'s>, Value<'s>, Value<'s>) -> JsResult<bool>;

/// How a new wrapper gets its prototype (`Scope::make_wrapper`).
#[derive(Clone, Copy)]
enum WrapperProto<'a> {
    /// Its class's shape in the realm (the class's own prototype).
    Shape(sys::spi::JSWrapperShapeRef),
    /// Any prototype, set after the object is made.
    Value(Value<'a>),
}

/// The `RealmInner::shapes` entry of a class whose wrappers are made without
/// a shape (no patched JSC, or it made none): the shape is not asked for
/// again. No shape has this address.
const NO_SHAPE: sys::spi::JSWrapperShapeRef = ptr::dangling_mut::<c_void>();

/// Embedder step of [`Scope::report_exception`] (HTML "report an exception"
/// fires an `error` event at the Window); true means the exception was
/// handled and the engine hooks are not told.
pub type ExceptionReporter = for<'s> fn(&Scope<'s>, &JsException) -> bool;

/// The embedder's setup of a deferred realm ([`Engine::defer_realm_in_current_thread`]),
/// run right after the realm's context and interfaces are made, when it is
/// first entered.
pub type DeferredSetup = Box<dyn FnOnce(&Realm) -> JsResult<()>>;

/// What the lean member dispatch needs of a realm, behind one pointer that
/// every wrapper payload of the realm holds ([`Header::core`]): the context
/// (null once the realm is disposed) and the realm. It outlives the realm
/// (the payloads share it), so a payload whose realm is gone still reads a
/// null context here instead of a freed realm.
pub(crate) struct RealmCore {
    ctx: Cell<sys::JSContextRef>,
    /// The realm's own `Rc`, aliased without a count of its own (never
    /// dropped): handed out as `&Rc<RealmInner>` only while `ctx` is set,
    /// i.e. before `RealmInner::dispose`, which every drop of the realm runs
    /// first.
    realm: std::cell::OnceCell<std::mem::ManuallyDrop<Rc<RealmInner>>>,
}

impl RealmCore {
    fn new() -> RealmCore {
        RealmCore { ctx: Cell::new(ptr::null()), realm: std::cell::OnceCell::new() }
    }

    /// The live realm's context and the realm, with no reference count
    /// changed. The realm stays alive for as long as a lean callback uses it.
    ///
    /// Invariant: lean callbacks never run page script, so nothing can drop
    /// a realm handle while one holds this borrow. `pure_member_call` keeps it
    /// by sending calls with object arguments (whose conversion runs script)
    /// to the full dispatch; debug builds check it (`crate::class::LeanCall`).
    #[inline]
    pub(crate) fn live(&self) -> Option<(sys::JSContextRef, &Rc<RealmInner>)> {
        let ctx = self.ctx.get();
        if ctx.is_null() {
            return None;
        }
        Some((ctx, self.realm.get()?))
    }
}

/// Number of entries in `RealmInner::wrap_cache`.
const WRAP_CACHE_SIZE: usize = 4;

/// Cached lookup entry for `Scope::wrap` / `Scope::wrap_tracked_with` / `Scope::wrap_new`.
#[derive(Clone, Copy)]
struct WrapCacheEntry {
    ty: TypeId,
    id: ClassId,
    info: *const class::ClassInfo,
    shape: sys::spi::JSWrapperShapeRef,
    proto: sys::JSValueRef,
    ctor: sys::JSObjectRef,
}

impl WrapCacheEntry {
    const EMPTY: WrapCacheEntry = WrapCacheEntry {
        ty: TypeId::of::<()>(),
        id: 0,
        info: ptr::null(),
        shape: ptr::null_mut(),
        proto: ptr::null(),
        ctor: ptr::null_mut(),
    };
}

pub(crate) struct RealmInner {
    pub(crate) id: RealmId,
    name: String,
    origin: RefCell<Option<String>>,
    pub(crate) engine: Rc<EngineInner>,
    /// Null while the realm is deferred (`deferred` holds its setup) and
    /// once it is disposed.
    pub(crate) ctx: Cell<sys::JSGlobalContextRef>,
    /// A realm made with its id, name and origin but without a context yet:
    /// the context, interfaces and this setup are made by the first
    /// [`Realm::scope`]. Playwright's utility world is created for every
    /// document and entered only by its actions, and a realm costs about
    /// 1.3 ms of CPU.
    deferred: RefCell<Option<DeferredSetup>>,
    /// The lean dispatch's view of this realm (see [`RealmCore`]).
    pub(crate) core: Rc<RealmCore>,
    /// Interface prototype objects by class id, null until the class is
    /// first populated (`materialize`) and past the classes this realm was
    /// created with. Kept alive by `interfaces[0]`, which only `materialize`
    /// writes, so a wrap reads its prototype without a lookup.
    protos: RefCell<Vec<sys::JSValueRef>>,
    /// The structure of each class's wrappers with its prototype of this
    /// realm (patched JSC, `JSWrapperShapeCreate`), by class id: made with
    /// the first wrapper, which every later one then starts with (null: not
    /// made yet; [`NO_SHAPE`]: none). Released by `dispose`.
    shapes: RefCell<Vec<sys::spi::JSWrapperShapeRef>>,
    /// 4-entry inline cache for `Scope::wrap` / `Scope::wrap_tracked_with`
    /// (avoids thrashing when wrapping alternating DOM node/element types).
    /// Stored behind `UnsafeCell` so lookups read one slot without copying
    /// the whole array on every wrap. Works on both patched JSC (with shape)
    /// and system JSC (`NO_SHAPE` + proto). Cleared on dispose.
    wrap_cache: std::cell::UnsafeCell<[WrapCacheEntry; WRAP_CACHE_SIZE]>,
    wrap_cache_next: Cell<usize>,
    /// The arrays `installInterfaces` returned, protected for the realm's
    /// life: prototypes, the constructor functions behind the interface
    /// proxies, and the interface objects as seen by script (the proxies).
    /// Three protections per realm instead of three per class.
    interfaces: RefCell<Option<[Persistent; 3]>>,
    /// Trusted Types for eval and Function (patched JSC 0035): the functions
    /// [`Scope::set_compile_strings_hooks`] installed.
    compile_hooks: RefCell<Option<[Persistent; 2]>>,
    /// Whether each class's members are installed in this realm.
    populated: RefCell<Vec<bool>>,
    /// Whether each class's JS constructor / interface object has been created.
    interface_created: RefCell<Vec<bool>>,
    /// Recursion guard while `defineExposed` replaces a `CustomValue` on `global`.
    defining_exposed: Cell<Option<ClassId>>,
    /// Global class chain ids whose interface prototypes use `immutable_proto_class`.
    immutable_chain_ids: RefCell<Vec<ClassId>>,
    /// Prototype members to delete when a lazy class is first populated.
    deferred_proto_deletes: RefCell<Vec<(ClassId, &'static [&'static str])>>,
    identity: RefCell<rustc_hash::FxHashMap<IdentityKey, sys::JSWeakRef>>,
    /// One JavaScript string per shared host string (by pointer identity),
    /// protected for the realm's life: `tagName` and friends return the same
    /// few dozen values tens of thousands of times per selector query, and a
    /// fresh JSString each time was most of their cost. The `Arc` keeps the
    /// key's address from being reused.
    pub(crate) shared_strings: RefCell<rustc_hash::FxHashMap<usize, (std::sync::Arc<str>, sys::JSValueRef)>>,
    /// One weakly held JavaScript string per interned host string (atoms:
    /// ids, class values, local names), see `crate::interned`.
    pub(crate) interned: RefCell<crate::interned::InternedStrings>,
    /// The payloads of this realm's member functions (patched JSC only):
    /// `dispose` clears their `realm`, so they do not keep this allocation
    /// alive, and hands them to the engine, which frees them once the
    /// realm's global object is dead (`EngineInner::retire_members`).
    member_fns: RefCell<Vec<Box<class::MemberPayload>>>,
    helpers: RefCell<Option<Persistent>>,
    cold_helpers_loaded: Cell<bool>,
    helper_cache: RefCell<rustc_hash::FxHashMap<&'static str, Persistent>>,
    /// The realm's `Object.prototype`, `Function.prototype`, `DOMException`,
    /// intrinsic error constructors (`[Type, Range, Syntax, Reference]`), and
    /// `H.then` helper — all kept alive by `self.helpers` (`H._intrinsics`),
    /// avoiding 3 extra `Persistent` roots and `RefCell` borrows on hot paths.
    object_proto: Cell<sys::JSValueRef>,
    function_proto: Cell<sys::JSValueRef>,
    dom_exception: Cell<sys::JSObjectRef>,
    error_ctors: Cell<[sys::JSObjectRef; 4]>,
    then_helper: Cell<sys::JSObjectRef>,
    /// Functions compiled by `call_function*`, keyed by source: CDP clients
    /// send the same (large) `functionDeclaration` on every call.
    fn_cache: RefCell<rustc_hash::FxHashMap<u64, (String, Persistent)>>,
    module_loader: Cell<*mut c_void>,
    module_fetcher: RefCell<Option<Rc<dyn ModuleFetcher>>>,
    native_callback_hook: RefCell<Option<NativeCallbackHook>>,
    has_native_callback_hook: Cell<bool>,
    has_popup_proxies: Cell<bool>,
    has_cross_origin_windows: Cell<bool>,
    unhandled_rejection_handler: Cell<Option<UnhandledRejectionHandler>>,
    /// HTML's rejected promise lists (`crate::rejections`).
    pub(crate) rejections: RefCell<crate::rejections::Rejections>,
    exception_reporter: Cell<Option<ExceptionReporter>>,
    /// Optional cheap test of whether the hook has anything to do; when it
    /// says no, the hook (and the rooting of the callback result) is skipped.
    native_callback_pending: RefCell<Option<Rc<dyn Fn() -> bool>>>,
    native_callback_hook_active: Cell<bool>,
    /// Sources of top-level modules passed to `eval_module`; JSC requests the
    /// entry module itself through the fetch hook.
    inline_modules: RefCell<HashMap<String, String>>,
    /// Inline module script identities and their base URLs
    /// ([`Scope::inline_module_identity`]).
    inline_module_bases: RefCell<HashMap<String, String>>,
    /// Pairs of `(serialized_base_url, resolved_url)` recorded for non-top-level
    /// module fetches so later import maps do not override already-resolved URLs
    /// (HTML "merge existing and new import maps").
    resolved_modules: RefCell<Vec<(String, String)>>,
    has_import_map: Cell<bool>,
    embedder: RefCell<Option<Rc<dyn Any>>>,
    /// The realm's current event (`window.event`), set by the embedder
    /// around each listener call ([`Scope::set_current_event`]); null
    /// outside one. Held raw: the value is an argument of the running call
    /// (rooted by its frame), and the embedder restores the previous value,
    /// rooted the same way one frame up, when the call returns.
    current_event: Cell<sys::JSValueRef>,
    named_properties: RefCell<Option<Rc<dyn NamedProperties>>>,
    global_class: Option<ClassId>,
    /// Payload of the global object (set once; freed when the realm is dropped,
    /// never while a callback can still borrow it).
    global_payload: Cell<*mut Header>,
    /// `JSContextGetGlobalObject` of the realm's context, cached: the C API
    /// call takes the JSC lock and binding calls ask for it constantly.
    global_object: Cell<sys::JSObjectRef>,
    /// The global object behind that proxy (null when unknown). A custom
    /// accessor read as a global variable receives it as its receiver.
    global_target: Cell<sys::JSObjectRef>,
    /// True once a newer realm adopted this realm's global proxy via `adopt_global_proxy`,
    /// so `global_object` no longer reaches this realm's own global.
    proxy_adopted: Cell<bool>,
    /// True once `set_global_chain` installed a cross-origin shield on this realm.
    is_shield: Cell<bool>,
    /// The global has constant attributes ([`Scope::define_global_constant`]),
    /// whose values `dispose` releases.
    global_constants: Cell<bool>,
    /// What makes each lazy constant attribute's value on its first read
    /// ([`Scope::define_lazy_global_constant`]).
    lazy_constants: RefCell<Vec<(&'static str, LazyGlobalConstant)>>,
    /// The global class's own members were defined on the global itself at
    /// creation and its interface prototype object is still empty: its first
    /// population copies them there (`populate_class`).
    global_members_on_instance: Cell<bool>,
    /// `console.count` counters and `console.time` timers by label (empty,
    /// and unallocated, until script uses them).
    console_counts: RefCell<rustc_hash::FxHashMap<String, u64>>,
    console_timers: RefCell<rustc_hash::FxHashMap<String, std::time::Instant>>,
    /// Set while the realm lingers ([`Realm::linger`]): a weak handle on its
    /// global object, whose death ends the realm.
    linger: Cell<sys::JSWeakRef>,
}

impl RealmInner {
    pub(crate) fn named_properties(&self) -> Option<Rc<dyn NamedProperties>> {
        self.named_properties.borrow().clone()
    }

    #[inline]
    pub(crate) fn native_callback_hook(&self) -> Option<NativeCallbackHook> {
        if !self.has_native_callback_hook.get() || self.ctx.get().is_null() || self.native_callback_hook_active.get() {
            return None;
        }
        // Runs after every native callback: ask whether there is anything to
        // do before cloning the hook (the usual answer is no).
        if let Some(pending) = self.native_callback_pending.borrow().as_ref() {
            if !pending() {
                return None;
            }
        }
        self.native_callback_hook.borrow().clone()
    }

    pub(crate) fn run_native_callback_hook(&self, scope: &Scope<'_>, hook: NativeCallbackHook) {
        struct Reset<'a>(&'a Cell<bool>);
        impl Drop for Reset<'_> {
            fn drop(&mut self) {
                self.0.set(false);
            }
        }
        self.native_callback_hook_active.set(true);
        let _reset = Reset(&self.native_callback_hook_active);
        hook(scope);
    }

    pub(crate) fn global_ctx(&self) -> JsResult<sys::JSGlobalContextRef> {
        let c = self.ctx.get();
        if c.is_null() {
            Err(JsError::ContextDestroyed)
        } else {
            Ok(c)
        }
    }

    #[inline]
    pub(crate) fn dom_exception_ctor<'s>(&self, scope: &Scope<'s>) -> Option<Object<'s>> {
        let raw = self.dom_exception.get();
        (!raw.is_null()).then(|| unsafe { Object::from_raw(scope.ctx, raw) })
    }

    #[inline]
    pub(crate) fn error_ctor(&self, idx: usize) -> sys::JSObjectRef {
        self.error_ctors.get()[idx]
    }

    /// `helper` with the function handle kept per realm: a property read on
    /// the helpers object costs more than the call for the hot helpers.
    fn cached_helper<'s>(&self, scope: &Scope<'s>, name: &'static str) -> JsResult<Object<'s>> {
        if let Some(p) = self.helper_cache.borrow().get(name) {
            return p.get(scope).as_object().ok_or(JsError::Type("missing helper".into()));
        }
        let f = self.helper(scope, name)?;
        let mut p = Persistent::new(scope, f.value());
        if self.is_lingering() {
            // The helpers object, which the global holds, keeps the function.
            p.unroot();
        }
        self.helper_cache.borrow_mut().insert(name, p);
        Ok(f)
    }
    fn helper<'s>(&self, scope: &Scope<'s>, name: &'static str) -> JsResult<Object<'s>> {
        if !self.cold_helpers_loaded.get() && is_cold_helper(name) {
            self.load_cold_helpers(scope)?;
        }
        let h = self.helpers.borrow();
        let h = h.as_ref().ok_or(JsError::ContextDestroyed)?.get(scope);
        h.as_object()
            .expect("helpers object")
            .get_atom(name)?
            .as_object()
            .ok_or(JsError::Type("missing helper".into()))
    }

    #[cold]
    #[inline(never)]
    fn load_cold_helpers(&self, scope: &Scope<'_>) -> JsResult<()> {
        let h = {
            let h = self.helpers.borrow();
            h.as_ref().ok_or(JsError::ContextDestroyed)?.get(scope)
        };
        let init = scope
            .eval_static(HELPERS_COLD_JS, "lightpanda://internal/helpers_cold.js")?
            .as_object()
            .ok_or(JsError::Type("cold helpers init".into()))?;
        let h_obj = h.as_object().expect("helpers object");
        let intrinsics = h_obj
            .get_atom("_coldIntrinsics")?
            .as_object()
            .ok_or(JsError::Type("cold intrinsics".into()))?
            .call(None, &[])?;
        init.call(None, &[h, intrinsics])?;
        let _ = h_obj.delete("_coldIntrinsics");
        {
            let mut cache = self.helper_cache.borrow_mut();
            cache.remove("isCrossOriginWindow");
            cache.remove("isPopupWindowProxy");
            cache.remove("accessiblePopupWindow");
        }
        self.cold_helpers_loaded.set(true);
        Ok(())
    }

    /// Entry `id` of interface list `list` (0 prototypes, 1 constructor
    /// functions, 2 interface objects); an error once disposed, and for a
    /// prototype not made yet (`materialize`).
    fn interface_object<'s>(&self, scope: &Scope<'s>, list: usize, id: ClassId) -> JsResult<Value<'s>> {
        if list != 0
            && self
                .interface_created
                .borrow()
                .get(id as usize)
                .is_some_and(|&created| !created)
        {
            ensure_interface_created(scope, id)?;
        }
        let lists = self.interfaces.borrow();
        let lists = lists.as_ref().ok_or(JsError::ContextDestroyed)?;
        if id as usize >= self.populated.borrow().len() {
            return Err(JsError::Type("class registered after this realm was created".into()));
        }
        let v = lists[list].get(scope).as_object().expect("interface list").get_index(id)?;
        if v.is_undefined() {
            return Err(JsError::Type("interface prototype read before its class was populated".into()));
        }
        Ok(v)
    }

    /// Prunes a batch of dead identity keys under a single `identity` borrow
    /// and a single hash lookup per key (`Entry::Occupied`).
    pub(crate) fn prune_identities(&self, keys: &[IdentityKey]) {
        let mut map = self.identity.borrow_mut();
        let group = self.engine.group();
        let spi = sys::spi::get();
        let (_, release, get) = spi.weak().expect("weak caps checked");
        if let Some(release_many) = spi.weak_release_many {
            let mut dead = Vec::new();
            for &key in keys {
                if let std::collections::hash_map::Entry::Occupied(entry) = map.entry(key) {
                    let weak = *entry.get();
                    // SAFETY: weak handles are owned by this map.
                    if unsafe { get(weak) }.is_null() {
                        dead.push(weak);
                        entry.remove();
                    }
                }
            }
            if !dead.is_empty() {
                unsafe { release_many(group, dead.as_ptr(), dead.len()) };
            }
        } else {
            for &key in keys {
                if let std::collections::hash_map::Entry::Occupied(entry) = map.entry(key) {
                    let weak = *entry.get();
                    // SAFETY: weak handles are owned by this map.
                    unsafe {
                        if get(weak).is_null() {
                            release(group, weak);
                            entry.remove();
                        }
                    }
                }
            }
        }
    }

    /// Whether the realm lingers ([`Realm::linger`]).
    pub(crate) fn is_lingering(&self) -> bool {
        !self.linger.get().is_null()
    }

    /// A lingering realm whose global object the collector found dead: no
    /// object of the realm is left to call into it.
    pub(crate) fn global_dead(&self) -> bool {
        let weak = self.linger.get();
        if weak.is_null() {
            return false;
        }
        let Some((_, _, get)) = sys::spi::get().weak() else { return true };
        // SAFETY: the realm's own live handle.
        unsafe { get(weak) }.is_null()
    }

    /// Every `Persistent` the realm itself roots: what keeps its global
    /// object alive besides the context's retain.
    fn for_each_root(&self, f: &mut dyn FnMut(&mut Persistent)) {
        if let Some(lists) = self.interfaces.borrow_mut().as_mut() {
            lists.iter_mut().for_each(&mut *f);
        }
        if let Some(p) = self.helpers.borrow_mut().as_mut() {
            f(p);
        }
        self.helper_cache.borrow_mut().values_mut().for_each(&mut *f);
        self.fn_cache.borrow_mut().values_mut().for_each(|(_, p)| f(p));
    }

    pub(crate) fn dispose(&self) {
        // A lean callback on the stack may hold this realm by `live()`'s
        // uncounted borrow: page script ran inside one (debug check).
        crate::class::assert_not_in_lean_call();
        // First: no lean callback may reach the realm from here on.
        self.core.ctx.set(ptr::null());
        let ctx = self.ctx.replace(ptr::null_mut());
        if ctx.is_null() {
            return;
        }
        // A lingering realm whose global died has no context left to use.
        let lingering = self.is_lingering();
        let dead = self.global_dead();
        let weak = self.linger.replace(ptr::null_mut());
        if !weak.is_null() {
            if let Some((_, release, _)) = sys::spi::get().weak() {
                // SAFETY: the realm's own handle, released once.
                unsafe { release(self.engine.group(), weak) };
            }
        }
        self.global_object.set(ptr::null_mut());
        {
            // A lingering realm whose global died may find its context's
            // address taken by a newer realm's: remove only its own entry.
            let mut realms = self.engine.realms.borrow_mut();
            let me: *const RealmInner = self;
            if realms.get(&(ctx as usize)).is_some_and(|w| std::ptr::eq(w.as_ptr(), me)) {
                realms.remove(&(ctx as usize));
            }
        }
        let loader = self.module_loader.replace(ptr::null_mut());
        if !loader.is_null() {
            unsafe { sys::modules::pyro_jsc_module_loader_release(loader) };
        }
        self.module_fetcher.borrow_mut().take();
        // Release captured embedder state without holding the hook cell borrow.
        self.has_native_callback_hook.set(false);
        drop(self.native_callback_hook.take());
        self.unhandled_rejection_handler.set(None);
        if let Ok(mut rejections) = self.rejections.try_borrow_mut() {
            rejections.clear(self.ctx.get() as sys::JSContextRef);
        }
        self.exception_reporter.set(None);
        drop(self.native_callback_pending.take());
        self.protos.borrow_mut().clear();
        // SAFETY: `!Send`, single-threaded; no references into `wrap_cache` escape.
        unsafe { *self.wrap_cache.get() = [WrapCacheEntry::EMPTY; WRAP_CACHE_SIZE] };
        self.wrap_cache_next.set(0);
        let shapes = std::mem::take(&mut *self.shapes.borrow_mut());
        if let Some(release) = sys::spi::get().wrapper_shape_release {
            for shape in shapes.into_iter().filter(|&s| !s.is_null() && s != NO_SHAPE) {
                // SAFETY: made by `JSWrapperShapeCreate` in this realm's group.
                unsafe { release(self.engine.group(), shape) };
            }
        }
        self.interfaces.borrow_mut().take();
        self.compile_hooks.borrow_mut().take();
        self.populated.borrow_mut().clear();
        self.interface_created.borrow_mut().clear();
        self.defining_exposed.set(None);
        self.immutable_chain_ids.borrow_mut().clear();
        self.deferred_proto_deletes.borrow_mut().clear();
        self.helpers.borrow_mut().take();
        self.helper_cache.borrow_mut().clear();
        self.object_proto.set(ptr::null());
        self.function_proto.set(ptr::null());
        self.dom_exception.set(ptr::null_mut());
        self.error_ctors.set([ptr::null_mut(); 4]);
        self.then_helper.set(ptr::null_mut());
        self.fn_cache.borrow_mut().clear();
        let member_fns = std::mem::take(&mut *self.member_fns.borrow_mut());
        for p in &member_fns {
            // No reference into the cell is held (`member_call_data`).
            drop(p.realm.take());
        }
        // The functions may outlive the realm (script elsewhere holds one),
        // their global with them: the payloads go when it does.
        if dead {
            // Their functions died with the global.
            drop(member_fns);
        } else {
            let global = match self.global_target.get() {
                // SAFETY: the context is still retained, or (lingering) its
                // global object is alive.
                g if g.is_null() => unsafe { sys::JSContextGetGlobalObject(ctx) },
                g => g,
            };
            self.engine.retire_members(global, member_fns);
        }
        #[cfg(debug_assertions)]
        {
            let me: *const RealmInner = self;
            let payloads = self.engine.member_payloads.borrow();
            debug_assert!(
                payloads.iter().all(|p| unsafe { (*p.realm.as_ptr()).as_ref() }.is_none_or(|w| w.as_ptr() != me)),
                "every member payload of a disposed realm has its realm cleared"
            );
        }
        let spi = sys::spi::get();
        if let Some(release_many) = spi.weak_release_many {
            let handles: Vec<sys::JSWeakRef> = self.identity.borrow_mut().drain().map(|(_, w)| w).collect();
            if !handles.is_empty() {
                unsafe { release_many(self.engine.group(), handles.as_ptr(), handles.len()) };
            }
        } else if let Some((_, release, _)) = spi.weak() {
            for (_, w) in self.identity.borrow_mut().drain() {
                unsafe { release(self.engine.group(), w) };
            }
        }
        if let Some(tracked) = sys::spi::get().tracked().filter(|_| !lingering) {
            // Owned wrappers: nothing keeps them any more (the payloads stay
            // until their objects die). A lingering realm let them go.
            // SAFETY: the realm's still-retained context.
            unsafe { (tracked.release)(ctx) };
        }
        for (_, (_, v)) in self.shared_strings.borrow_mut().drain() {
            // SAFETY: protected by `shared_string`; the root context is of
            // the same VM and live (a lingering realm's may not be).
            unsafe { sys::JSValueUnprotect(if dead { self.engine.root_ctx() } else { ctx }, v) };
        }
        self.interned.borrow_mut().clear(self.engine.group());
        self.embedder.borrow_mut().take();
        self.current_event.set(ptr::null());
        self.named_properties.borrow_mut().take();
        if self.global_constants.replace(false) && !dead {
            if let Some(clear) = sys::spi::get().clear_constant_accessors {
                // SAFETY: the live global behind this realm's proxy, on its
                // still-retained context. Its constants (a window's document)
                // would otherwise live as long as the global object, which
                // script elsewhere may hold (a stale `contentWindow`); a lazy
                // one not read yet is never made.
                unsafe { clear(ctx, self.global_target.get()) };
            }
        }
        drop(std::mem::take(&mut *self.lazy_constants.borrow_mut()));
        if lingering {
            // `linger` gave up the retain and reported the realm destroyed.
            return;
        }
        // SAFETY: we owned one retain on the global context.
        unsafe { sys::JSGlobalContextRelease(ctx) };
        if let Some(h) = self.engine.hooks() {
            h.realm_destroyed(self.id);
        }
    }
}

impl Drop for RealmInner {
    fn drop(&mut self) {
        self.dispose();
        let h = self.global_payload.replace(ptr::null_mut());
        if !h.is_null() {
            // SAFETY: owned payload; no Scope of this realm exists any more
            // (scopes borrow the Rc that is being dropped).
            unsafe { ((*h).drop_fn)(h) };
        }
    }
}

/// Owning handle to a realm. Cloning shares it; the realm is disposed by
/// [`Realm::dispose`] or when the last handle (and any in-flight callback) drops.
#[derive(Clone)]
pub struct Realm {
    pub(crate) inner: Rc<RealmInner>,
}

impl Realm {
    /// The live realm `id` of this thread's engine. A deferred realm is not
    /// found until it is made (its first [`Realm::scope`]): the lookup walks
    /// the engine's contexts, and it has none yet. Callers that must reach
    /// one keep its handle (a frame's world list) instead.
    pub fn by_id(id: RealmId) -> Option<Realm> {
        let inner = crate::engine::find_realm_by_id(id)?;
        (!inner.ctx.get().is_null()).then_some(Realm { inner })
    }

    /// Holds the execution time limit off while the embedder sets up this
    /// realm with its own code (no page script), as realm creation does: an
    /// armed limit costs every VM entry a read of the thread's CPU time.
    /// Without effect while JavaScript is on the stack.
    pub fn setup_without_watchdog(&self) -> impl Drop + '_ {
        crate::engine::WatchdogPause::new(&self.inner.engine)
    }

    pub fn set_unhandled_rejection_handler(&self, handler: UnhandledRejectionHandler) {
        self.inner.unhandled_rejection_handler.set(Some(handler));
    }

    /// HTML's promise rejection tracking for this realm (`unhandledrejection` from a task,
    /// `rejectionhandled`): see [`crate::RejectionHooks`]. Without the tracker
    /// ([`crate::rejection_tracking_available`]) the hooks are kept but never called, and
    /// [`Self::set_unhandled_rejection_handler`]'s handler runs as the microtask queue empties.
    pub fn set_rejection_hooks(&self, hooks: crate::RejectionHooks) {
        self.inner.rejections.borrow_mut().set_hooks(hooks);
    }

    /// Installs the embedder's "report an exception" step, run by
    /// [`Scope::report_exception`] before the engine hooks (`None` removes it).
    pub fn set_exception_reporter(&self, reporter: Option<ExceptionReporter>) {
        self.inner.exception_reporter.set(reporter);
    }

    pub fn id(&self) -> RealmId {
        self.inner.id
    }

    /// Whether native code entered this realm (called into its script: a timer, an event
    /// listener, a script, a promise reaction ...) since the embedder last called
    /// [`crate::reset_entered`]: which documents ran script in an event-loop task.
    pub fn entered_since_reset(&self) -> bool {
        let ctx = self.inner.ctx.get();
        !ctx.is_null() && crate::engine::entered_since_reset(ctx as sys::JSContextRef)
    }

    /// The long (5 ms or more) native promise settlements into this realm since the embedder last
    /// called [`crate::reset_entered`], taken: the continuations promise reactions ran
    /// ([`crate::SettleSpan`]).
    pub fn take_settle_spans(&self) -> Vec<crate::SettleSpan> {
        let ctx = self.inner.ctx.get();
        if ctx.is_null() {
            return Vec::new();
        }
        crate::engine::take_settle_spans(ctx as sys::JSContextRef)
    }

    pub fn name(&self) -> &str {
        &self.inner.name
    }

    pub fn origin(&self) -> Option<String> {
        self.inner.origin.borrow().clone()
    }

    /// Sets the origin used for root-relative module specifiers. For realms
    /// created ahead of their frame (see pyro-browser's spare realm); call
    /// before any script runs in the realm.
    /// Whether this JavaScriptCore can hand a global proxy to a new realm
    /// ([`Realm::adopt_global_proxy`], patch 0033).
    pub fn can_adopt_global_proxy() -> bool {
        sys::spi::get().adopt_global_proxy.is_some()
    }

    /// Makes `proxy`, the global proxy of an earlier realm of this engine (its
    /// `globalThis`, kept as a [`Persistent`]), this realm's global proxy: the
    /// proxy forwards to this realm's global from now on, also for the other
    /// realm's references to it. A frame's WindowProxy follows the frame to its
    /// next document this way. Call before any script of this realm runs.
    /// False when the JavaScriptCore lacks it or `proxy` is no global proxy.
    pub fn adopt_global_proxy(&self, proxy: &Persistent) -> JsResult<bool> {
        let Some(adopt) = sys::spi::get().adopt_global_proxy else { return Ok(false) };
        let ctx = self.inner.global_ctx()?;
        let raw = proxy.as_raw() as sys::JSObjectRef;
        // SAFETY: a live context; `proxy` is protected and of the same VM
        // (JSC checks that it is a global proxy of it).
        if !unsafe { adopt(ctx, raw) } {
            return Ok(false);
        }
        for other in self.inner.engine.realms.borrow().values().filter_map(Weak::upgrade) {
            if !Rc::ptr_eq(&other, &self.inner) && other.global_object.get() == raw {
                other.proxy_adopted.set(true);
            }
        }
        self.inner.proxy_adopted.set(false);
        self.inner.global_object.set(raw);
        Ok(true)
    }

    /// Whether this JavaScriptCore has the per-global switch for string compilation
    /// ([`Realm::deny_string_compilation`], patch 0035). Without it nothing can be refused per global.
    pub fn can_deny_string_compilation() -> bool {
        let spi = sys::spi::get();
        spi.set_compile_strings_callbacks.is_some() && spi.set_trusted_types_enforcement.is_some()
    }

    /// The realm's `eval`, `Function` and the other constructors that compile a string throw an `EvalError`
    /// whatever any page policy says: the engine's per-global switch for string compilation (patched JSC 0035,
    /// enforcement on, with a callback that refuses everything), for a realm that holds no code of its own. No
    /// function is rooted for it, so the realm stays collectable. False without the patch
    /// ([`Realm::can_deny_string_compilation`]).
    pub fn deny_string_compilation(&self) -> bool {
        let spi = sys::spi::get();
        let (Some(set), Some(enforce)) = (spi.set_compile_strings_callbacks, spi.set_trusted_types_enforcement) else {
            return false;
        };
        let ctx = self.inner.ctx.get();
        if ctx.is_null() {
            return false;
        }
        // SAFETY: the realm's live global context; both callbacks are plain functions.
        unsafe {
            if !set(ctx, Some(code_for_eval_deny), Some(can_compile_strings_deny)) {
                return false;
            }
            enforce(ctx, 2);
        }
        true
    }

    /// Whether this JavaScriptCore can chain a global's prototype ([`Realm::set_global_chain`], patch 0041).
    pub fn can_set_global_chain() -> bool {
        sys::spi::get().set_named_properties_chain.is_some()
    }

    /// Makes `interface` the prototype of this realm's global, above its named properties object, which
    /// inherits from `parent` (patch 0041's chain: global -> `interface` -> named properties object ->
    /// `parent`), keeping the global proxy. Only a realm made with a host `global_class` has a named
    /// properties object. A proxy adopted afterwards ([`Realm::adopt_global_proxy`]) takes the chain.
    /// False, changing nothing, when this JavaScriptCore or the realm cannot.
    pub fn set_global_chain(&self, interface: Object<'_>, parent: Object<'_>) -> JsResult<bool> {
        let Some(set) = sys::spi::get().set_named_properties_chain else { return Ok(false) };
        let ctx = self.inner.global_ctx()?;
        // SAFETY: a live context and two objects of its VM.
        let ok = unsafe { set(ctx, interface.raw, parent.raw) };
        if ok {
            self.inner.is_shield.set(true);
        }
        Ok(ok)
    }

    /// Whether this realm is a cross-origin `WindowShield` installed via [`Realm::set_global_chain`].
    pub fn is_shield(&self) -> bool {
        self.inner.is_shield.get()
    }

    /// Marks this realm's global as potentially cross-origin (patch 0057: `WindowShield` or `document.domain` set).
    pub fn set_may_be_cross_origin(&self, may_be: bool) {
        if let (Some(set), Ok(ctx)) = (sys::spi::get().set_global_may_be_cross_origin, self.inner.global_ctx()) {
            unsafe { set(ctx, may_be) };
        }
    }

    /// Returns this realm's underlying `JSGlobalObject` (not its `JSGlobalProxy`), rehomed into `s`.
    pub fn global_target_object<'s>(&self, s: &Scope<'s>) -> Option<Object<'s>> {
        let raw = self.inner.global_target.get();
        if raw.is_null() {
            return None;
        }
        Some(s.rehome_object(unsafe { Object::from_raw(s.ctx, raw) }))
    }

    pub fn set_origin(&self, origin: Option<String>) {
        *self.inner.origin.borrow_mut() = origin;
    }

    /// Disposed, or lingering ([`Realm::linger`]): gone for its embedder,
    /// though script elsewhere may still call into a lingering realm.
    pub fn is_disposed(&self) -> bool {
        (self.inner.ctx.get().is_null() && !self.is_deferred()) || self.inner.is_lingering()
    }

    /// Whether the realm still waits for its first [`Realm::scope`] to be
    /// made ([`Engine::defer_realm_in_current_thread`]): it has run no
    /// script and holds no object.
    pub fn is_deferred(&self) -> bool {
        self.inner.deferred.borrow().is_some()
    }

    /// Enters the realm, making it first if it was deferred. Fails after
    /// disposal or once the engine owner was dropped. Everything derived
    /// from the scope borrows this handle, which keeps the VM alive.
    pub fn scope(&self) -> JsResult<Scope<'_>> {
        if self.inner.ctx.get().is_null() && self.is_deferred() {
            self.materialize_deferred()?;
        }
        let ctx = self.inner.global_ctx()?;
        // A lingering realm's context lives only as long as its global.
        if self.inner.engine.is_shut_down() || self.inner.global_dead() {
            return Err(JsError::ContextDestroyed);
        }
        Ok(Scope { ctx: ctx as sys::JSContextRef, realm: &self.inner })
    }

    /// Makes a deferred realm: its context and interfaces, then the
    /// embedder's setup. A failure disposes it.
    #[cold]
    #[inline(never)]
    fn materialize_deferred(&self) -> JsResult<()> {
        let setup = self.inner.deferred.borrow_mut().take().ok_or(JsError::ContextDestroyed)?;
        let result = make_context(self).and_then(|()| setup(self));
        if result.is_err() {
            self.inner.dispose();
        }
        result
    }

    /// Tears the realm down now: callbacks into its functions afterwards throw
    /// "Execution context was destroyed.", as reads of its global's constant
    /// attributes do (their values are released), persistent prototypes are
    /// released and `EngineHooks::realm_destroyed` fires. Idempotent. A
    /// deferred realm is never made.
    pub fn dispose(&self) {
        drop(self.inner.deferred.borrow_mut().take());
        self.inner.dispose();
    }

    /// Disposes the realm once nothing can reach it any more, instead of now,
    /// and keeps it usable until then: the realm of a document its frame
    /// navigated away from, whose objects other documents' script may still
    /// hold (HTML keeps such a Document usable; it is only not fully active).
    ///
    /// The realm gives up every root of its own (its context's retain, its
    /// protected interface lists and helpers, the wrappers it kept alive and
    /// its wrapper shapes); its global object holds them instead, in a hidden
    /// array, so the realm lives exactly as long as script anywhere reaches
    /// one of its objects. The engine disposes it at a safe point after the
    /// collector finds the global dead (`EngineInner::release_dead_members`).
    /// The embedder must have dropped its own roots into the realm first
    /// (listeners, timers, pinned wrappers), or the realm stays alive as long
    /// as they do. Values a lingering realm's script roots again
    /// (`Persistent::new`) keep it too, until they are dropped.
    ///
    /// No longer listed by [`Realm::by_id`], and reported destroyed to the
    /// engine hooks now. Returns false when it cannot linger (no weak handles
    /// or hidden properties in this JavaScriptCore, or a realm already gone):
    /// the caller then disposes it.
    pub fn linger(&self) -> bool {
        self.linger_holding(None)
    }

    /// [`Realm::linger`], with the roots kept in a hidden property of `holder` instead of a property of the
    /// global: for a realm whose global scripts can list the properties of (a shielded window), and so must not
    /// hold them. `holder` must be an object of a host class (it takes hidden properties) that the global
    /// reaches (its prototype chain), or the realm would not live as long as it is used. False when it cannot.
    pub fn linger_in(&self, holder: Object<'_>) -> bool {
        self.linger_holding(Some(holder.raw))
    }

    fn linger_holding(&self, holder: Option<sys::JSObjectRef>) -> bool {
        let inner = &self.inner;
        if inner.is_lingering() || inner.engine.is_shut_down() || inner.deferred.borrow().is_some() {
            return false;
        }
        let spi = sys::spi::get();
        let Some((create, _, _)) = spi.weak() else { return false };
        let ctx = inner.ctx.get();
        if ctx.is_null() {
            return false;
        }
        crate::class::assert_not_in_lean_call();
        let target = match inner.global_target.get() {
            t if t.is_null() => inner.global_object.get(),
            t => t,
        };
        if target.is_null() {
            return false;
        }
        let mut roots = Vec::new();
        inner.for_each_root(&mut |p| roots.push(p.as_raw()));
        let mut exception = ptr::null();
        // SAFETY: live, retained context; the values are protected.
        let array = unsafe { sys::JSObjectMakeArray(ctx, roots.len(), roots.as_ptr(), &mut exception) };
        if array.is_null() {
            return false;
        }
        // SAFETY: live context; `target` is its global.
        unsafe {
            if let Some(holder) = holder {
                // A hidden property of the holder (GC-traced; no script can name or list it): the holder is an
                // object of a host class the global's prototype chain reaches, so the realm lives as long as the
                // global does and nothing is added to the global's own properties.
                let set = spi.set_private_property;
                if !set.is_some_and(|set| set(ctx, holder, crate::string::atom_raw("pyro lingering roots"), array as sys::JSValueRef)) {
                    return false;
                }
            } else {
                // Under a symbol no script has (the global is no host object that takes hidden properties):
                // non-enumerable, fixed; listed by `getOwnPropertySymbols` of whoever holds the global.
                let key = sys::JSValueMakeSymbol(ctx, crate::string::atom_raw("pyro lingering roots"));
                let attributes = sys::kJSPropertyAttributeReadOnly
                    | sys::kJSPropertyAttributeDontEnum
                    | sys::kJSPropertyAttributeDontDelete;
                let mut exception = ptr::null();
                sys::JSObjectSetPropertyForKey(ctx, target, key, array as sys::JSValueRef, attributes, &mut exception);
                if !exception.is_null() {
                    return false;
                }
            }
        }
        inner.for_each_root(&mut |p| p.unroot());
        if let Some(tracked) = spi.tracked() {
            // SAFETY: the realm's still-retained context.
            unsafe { (tracked.release)(ctx) };
        }
        // A shape holds its structure, and the structure the global: release
        // them, and wrap with the prototype from now on.
        unsafe { *inner.wrap_cache.get() = [WrapCacheEntry::EMPTY; WRAP_CACHE_SIZE] };
        inner.wrap_cache_next.set(0);
        let classes = inner.populated.borrow().len().max(inner.shapes.borrow().len());
        let shapes = std::mem::replace(&mut *inner.shapes.borrow_mut(), vec![NO_SHAPE; classes]);
        if let Some(release) = spi.wrapper_shape_release {
            for shape in shapes.into_iter().filter(|&s| !s.is_null() && s != NO_SHAPE) {
                // SAFETY: made by `JSWrapperShapeCreate` in this realm's group.
                unsafe { release(inner.engine.group(), shape) };
            }
        }
        let loader = inner.module_loader.replace(ptr::null_mut());
        if !loader.is_null() {
            unsafe { sys::modules::pyro_jsc_module_loader_release(loader) };
        }
        inner.module_fetcher.borrow_mut().take();
        // SAFETY: a live object of this engine's VM.
        inner.linger.set(unsafe { create(inner.engine.group(), target) });
        // SAFETY: we owned one retain on the global context; the context
        // stays valid while its global object lives.
        unsafe { sys::JSGlobalContextRelease(ctx) };
        inner.engine.lingering.borrow_mut().push(inner.clone());
        if let Some(h) = inner.engine.hooks() {
            h.realm_destroyed(inner.id);
        }
        true
    }

    /// Whether the realm lingers ([`Realm::linger`]) and is not disposed yet.
    pub fn is_lingering(&self) -> bool {
        self.inner.is_lingering()
    }

    /// Sets the payload of the global object (realm created with `global_class`).
    /// May be called once; the payload lives until the realm is dropped.
    pub fn set_global_data<C: JsClass>(&self, data: C::Data) -> JsResult<()> {
        self.inner.global_ctx()?;
        let id = self
            .inner
            .engine
            .classes
            .borrow()
            .id_of::<C>()
            .ok_or_else(|| JsError::Type(format!("{} not registered", C::NAME).into()))?;
        if self.inner.global_class != Some(id) {
            return Err(JsError::Type(format!("realm global is not a {}", C::NAME).into()));
        }
        if !self.inner.global_payload.get().is_null() {
            return Err(JsError::Type("global data already set".into()));
        }
        let h = class::new_payload(&self.inner.engine, id, Kind::Instance, &self.inner, None, data);
        self.inner.global_payload.set(h);
        Ok(())
    }

    /// Replaces the payload of the global object (`set_global_data`): a
    /// window object reused by its browsing context's next document (HTML:
    /// the first navigation from an initial about:blank document to a
    /// same-origin one keeps the Window). Not from inside a callback that
    /// borrows the old payload. Errors as `set_global_data`, and when no
    /// payload was set.
    pub fn replace_global_data<C: JsClass>(&self, data: C::Data) -> JsResult<()> {
        self.inner.global_ctx()?;
        let id = self
            .inner
            .engine
            .classes
            .borrow()
            .id_of::<C>()
            .ok_or_else(|| JsError::Type(format!("{} not registered", C::NAME).into()))?;
        if self.inner.global_class != Some(id) {
            return Err(JsError::Type(format!("realm global is not a {}", C::NAME).into()));
        }
        if self.inner.global_payload.get().is_null() {
            return Err(JsError::Type("no global data to replace".into()));
        }
        let h = class::new_payload(&self.inner.engine, id, Kind::Instance, &self.inner, None, data);
        let old = self.inner.global_payload.replace(h);
        // SAFETY: the owned payload, which no scope borrows outside a callback.
        unsafe { ((*old).drop_fn)(old) };
        Ok(())
    }

    /// Attaches embedder state reachable from callbacks via [`Scope::embedder`].
    pub fn set_embedder<T: Any>(&self, data: Rc<T>) {
        *self.inner.embedder.borrow_mut() = Some(data);
    }

    /// Answers the names the global lacks, through the named properties object
    /// in a window realm's prototype chain. Needs the patched JavaScriptCore.
    pub fn set_named_properties(&self, named: Rc<dyn NamedProperties>) {
        *self.inner.named_properties.borrow_mut() = Some(named);
    }

    /// Installs a scheduling hook after native callback bodies return and before
    /// JavaScript resumes, including normal error returns. Returned values stay
    /// rooted while it runs. Termination and destroyed realms skip the hook.
    ///
    /// Use this to inspect pending work and enqueue a microtask, not to deliver
    /// observer callbacks or dispose the realm. The callback body's local borrows
    /// have ended; an outer reentrant native callback may still hold borrows, so
    /// embedders must check those safely. Hook-induced callbacks in this realm do
    /// not recursively invoke the hook. Ordinary nested callbacks do invoke it.
    /// Capture embedder state weakly to avoid cycles. Disposal clears the hook;
    /// passing `None` uninstalls it. Panics become native-callback JS errors.
    pub fn set_native_callback_hook(&self, hook: Option<NativeCallbackHook>) -> JsResult<()> {
        self.scope()?;
        self.inner.has_native_callback_hook.set(hook.is_some());
        drop(self.inner.native_callback_hook.replace(hook));
        Ok(())
    }

    /// Lets the native callback hook be skipped while `pending` returns false.
    /// It must return true whenever the hook would do anything.
    pub fn set_native_callback_pending(&self, pending: Option<Rc<dyn Fn() -> bool>>) -> JsResult<()> {
        self.scope()?;
        drop(self.inner.native_callback_pending.replace(pending));
        Ok(())
    }

    /// Runs `f` with the native callback hook enabled again for the native
    /// callbacks `f` causes in this realm, when called from inside the hook
    /// (elsewhere it only runs `f`). For a hook that itself runs page script
    /// (HTML post-connection steps execute an inserted `<script>` before the
    /// inserting call returns): that script's own DOM calls need the hook.
    pub fn reenter_native_callback_hook<R>(&self, f: impl FnOnce() -> R) -> R {
        struct Restore<'a>(&'a Cell<bool>, bool);
        impl Drop for Restore<'_> {
            fn drop(&mut self) {
                self.0.set(self.1);
            }
        }
        let active = &self.inner.native_callback_hook_active;
        let _restore = Restore(active, active.replace(false));
        f()
    }

    pub fn set_module_fetcher(&self, fetcher: Option<Rc<dyn ModuleFetcher>>) {
        *self.inner.module_fetcher.borrow_mut() = fetcher;
    }

    /// The fetcher [`Realm::set_module_fetcher`] installed.
    pub fn module_fetcher(&self) -> Option<Rc<dyn ModuleFetcher>> {
        self.inner.module_fetcher.borrow().clone()
    }

    pub fn ptr_eq(&self, other: &Realm) -> bool {
        Rc::ptr_eq(&self.inner, &other.inner)
    }

    /// A non-owning handle (does not keep the realm alive).
    pub fn downgrade(&self) -> WeakRealm {
        WeakRealm(Rc::downgrade(&self.inner))
    }

    /// Payloads of wrappers the collector finalized that wait for the next
    /// [`crate::Engine::drain_finalized`] (engine-wide).
    pub fn pending_finalizers(&self) -> usize {
        self.inner.engine.pending_finalizers()
    }
}

/// Non-owning realm handle; see [`Realm::downgrade`].
#[derive(Clone)]
pub struct WeakRealm(std::rc::Weak<RealmInner>);

impl WeakRealm {
    /// [`Realm::pending_finalizers`] of the realm while it is alive and not
    /// disposed, else 0, with no reference count touched: for a check that
    /// runs after every native callback.
    pub fn pending_finalizers(&self) -> usize {
        if self.0.strong_count() == 0 {
            return 0;
        }
        // SAFETY: a strong count above zero means the value is alive, and it
        // stays so: `Rc` is single-threaded and nothing below drops a
        // handle. The borrowed handle is never dropped, so no count changes.
        let realm = std::mem::ManuallyDrop::new(Realm { inner: unsafe { Rc::from_raw(self.0.as_ptr()) } });
        if realm.is_disposed() {
            0
        } else {
            realm.pending_finalizers()
        }
    }

    /// The realm, if still alive and not disposed.
    pub fn upgrade(&self) -> Option<Realm> {
        // A lingering realm is still entered by the script that reaches it.
        self.0
            .upgrade()
            .map(|inner| Realm { inner })
            .filter(|r| !r.is_disposed() || (r.inner.is_lingering() && !r.inner.global_dead()))
    }
}

impl std::fmt::Debug for Realm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Realm({}, {:?})", self.inner.id.0, self.inner.name)
    }
}

/// Working handle inside a realm, valid for `'s`. Created by
/// [`Realm::scope`] or passed to native callbacks.
pub struct Scope<'s> {
    pub(crate) ctx: sys::JSContextRef,
    pub(crate) realm: &'s Rc<RealmInner>,
}

/// A property name as JavaScriptCore holds it.
#[derive(Clone, Copy)]
pub enum NameUnits<'a> {
    Latin1(&'a [u8]),
    Utf16(&'a [u16]),
}

/// The names of a window's named properties object (see
/// [`Realm::set_named_properties`]). Consulted only for names the global lacks;
/// members of `Object.prototype` win over it.
pub trait NamedProperties {
    /// False if `resolve` would find nothing. Runs on every global miss, outside
    /// the native callback machinery, so it must be cheap and call no JavaScript API.
    fn may_resolve(&self, name: NameUnits<'_>) -> bool;
    fn resolve<'s>(&self, scope: &Scope<'s>, name: &str) -> JsResult<Option<Value<'s>>>;
}

/// The realm of the current engine whose context is `ctx`: the realm a
/// native callback runs in. Callbacks that know a candidate (a member
/// function's or closure's own realm, a receiver's) try it first with
/// [`realm_if_ctx`]; this is for the rest.
pub(crate) fn realm_for_ctx(ctx: sys::JSContextRef) -> Option<Rc<RealmInner>> {
    if let Some(realm) = crate::engine::find_realm_for_global(ctx as sys::JSGlobalContextRef) {
        return Some(realm);
    }
    let global = unsafe { sys::JSContextGetGlobalContext(ctx) };
    crate::engine::find_realm_for_global(global)
}

thread_local! {
    /// Depth of [`Scope::compile_exempt`] calls on this thread.
    static COMPILE_EXEMPT: Cell<u32> = const { Cell::new(0) };
}

/// The realm's compile-strings hook `index` (0 code for eval, 1 can compile),
/// protected for the call: the call may replace it or dispose the realm.
fn compile_hook(ctx: sys::JSContextRef, index: usize) -> Option<Persistent> {
    let realm = realm_for_ctx(ctx)?;
    let hooks = realm.compile_hooks.borrow();
    hooks.as_ref().map(|h| h[index].clone())
}

unsafe extern "C" fn code_for_eval_hook(
    ctx: sys::JSContextRef,
    value: sys::JSObjectRef,
    exception: *mut sys::JSValueRef,
) -> sys::JSStringRef {
    let Some(f) = compile_hook(ctx, 0) else { return std::ptr::null_mut() };
    let arg = value as sys::JSValueRef;
    // SAFETY: JSC calls this with the lock held, `ctx` live and `exception`
    // writable; `f` is a protected function of this realm.
    unsafe {
        let r = sys::JSObjectCallAsFunction(ctx, f.as_raw() as sys::JSObjectRef, std::ptr::null_mut(), 1, &arg, exception);
        if r.is_null() || !(*exception).is_null() || !sys::JSValueIsString(ctx, r) {
            return std::ptr::null_mut();
        }
        sys::JSValueToStringCopy(ctx, r, exception)
    }
}

unsafe extern "C" fn code_for_eval_deny(
    _ctx: sys::JSContextRef,
    _value: sys::JSObjectRef,
    _exception: *mut sys::JSValueRef,
) -> sys::JSStringRef {
    std::ptr::null_mut()
}

unsafe extern "C" fn can_compile_strings_deny(
    _ctx: sys::JSContextRef,
    _compilation_type: std::os::raw::c_int,
    _code: sys::JSStringRef,
    _argument_count: usize,
    _arguments: *const sys::JSValueRef,
    _exception: *mut sys::JSValueRef,
) -> bool {
    false
}

unsafe extern "C" fn can_compile_strings_hook(
    ctx: sys::JSContextRef,
    compilation_type: std::os::raw::c_int,
    code: sys::JSStringRef,
    argument_count: usize,
    arguments: *const sys::JSValueRef,
    exception: *mut sys::JSValueRef,
) -> bool {
    if COMPILE_EXEMPT.with(Cell::get) > 0 {
        return true;
    }
    let Some(f) = compile_hook(ctx, 1) else { return true };
    let kind: &[u8] = match compilation_type {
        0 => b"Function\0",
        1 => b"eval\0",
        _ => b"indirect-eval\0",
    };
    // SAFETY: as in `code_for_eval_hook`; `arguments` holds `argument_count`
    // values (any count with a null pointer when zero).
    unsafe {
        let kind = sys::JSStringCreateWithUTF8CString(kind.as_ptr().cast());
        let mut args = vec![sys::JSValueMakeString(ctx, kind), sys::JSValueMakeString(ctx, code)];
        sys::JSStringRelease(kind);
        if argument_count > 0 && !arguments.is_null() {
            args.extend_from_slice(std::slice::from_raw_parts(arguments, argument_count));
        }
        let r = sys::JSObjectCallAsFunction(
            ctx,
            f.as_raw() as sys::JSObjectRef,
            std::ptr::null_mut(),
            args.len(),
            args.as_ptr(),
            exception,
        );
        !r.is_null() && (*exception).is_null() && sys::JSValueToBoolean(ctx, r)
    }
}

/// `candidate`, if it is what [`realm_for_ctx`] would find for `ctx`: a live
/// realm of a live engine whose global context is `ctx` (only the thread's
/// current engine is live, and a realm whose context is set is in its
/// engine's map). Costs a weak upgrade and two compares, no lookup.
#[inline]
pub(crate) fn realm_if_ctx(candidate: &Weak<RealmInner>, ctx: sys::JSContextRef) -> Option<Rc<RealmInner>> {
    let realm = candidate.upgrade()?;
    (realm.ctx.get() as sys::JSContextRef == ctx && !ctx.is_null() && realm.engine.is_live()).then_some(realm)
}

/// Whether `realm` is the realm `scope` works in.
#[inline]
pub(crate) fn is_scope_realm(realm: &Weak<RealmInner>, scope: &Scope<'_>) -> bool {
    std::ptr::eq(realm.as_ptr(), Rc::as_ptr(scope.realm))
}

impl<'s> Scope<'s> {
    /// Scope for a native callback (JSC is on the stack; not counted).
    pub(crate) fn new(ctx: sys::JSContextRef, realm: &'s Rc<RealmInner>) -> Scope<'s> {
        Scope { ctx, realm }
    }

    pub fn ctx(&self) -> sys::JSContextRef {
        self.ctx
    }

    /// Trusted Types for string compilation (patched JSC 0035). `code_for_eval`
    /// is called with an object passed to eval and returns its code (a
    /// TrustedScript's data) or null, which leaves it unevaluated.
    /// `can_compile` is called as (type, code, ...Function arguments), type
    /// "Function", "eval" (direct) or "indirect-eval", while the enforcement
    /// ([`Self::set_trusted_types_enforcement`]) is not none; it returns
    /// whether the code may compile, or throws. False without the patch.
    pub fn set_compile_strings_hooks(&self, code_for_eval: Object<'_>, can_compile: Object<'_>) -> bool {
        let Some(set) = sys::spi::get().set_compile_strings_callbacks else { return false };
        let ctx = self.realm.ctx.get();
        if ctx.is_null() {
            return false;
        }
        *self.realm.compile_hooks.borrow_mut() =
            Some([Persistent::new(self, code_for_eval.value()), Persistent::new(self, can_compile.value())]);
        // SAFETY: the realm's live global context; the callbacks find the
        // functions through the realm of the context they are called with.
        unsafe { set(ctx, Some(code_for_eval_hook), Some(can_compile_strings_hook)) }
    }

    /// Runs `f` with string compilation exempt from the compile-strings hook: the
    /// embedder's own compiles of code it already checked (an event handler
    /// content attribute through the Function constructor).
    pub fn compile_exempt<R>(&self, f: impl FnOnce() -> R) -> R {
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                COMPILE_EXEMPT.with(|c| c.set(c.get() - 1));
            }
        }
        COMPILE_EXEMPT.with(|c| c.set(c.get() + 1));
        let _reset = Reset;
        f()
    }

    /// The realm's `require-trusted-types-for 'script'` state for eval and
    /// Function: 0 none, 1 report-only, 2 enforced. False without patch 0035.
    pub fn set_trusted_types_enforcement(&self, level: i32) -> bool {
        let Some(set) = sys::spi::get().set_trusted_types_enforcement else { return false };
        let ctx = self.realm.ctx.get();
        if ctx.is_null() {
            return false;
        }
        // SAFETY: the realm's live global context.
        unsafe { set(ctx, level) };
        true
    }

    pub fn realm(&self) -> Realm {
        Realm { inner: self.realm.clone() }
    }

    pub fn realm_id(&self) -> RealmId {
        self.realm.id
    }

    /// This realm's original `DOMException` constructor (unaffected by
    /// page reassignment of the global).
    pub fn dom_exception(&self) -> Option<Object<'s>> {
        self.realm.dom_exception_ctor(self)
    }

    pub(crate) fn realm_inner(&self) -> &RealmInner {
        self.realm
    }

    pub(crate) fn engine_inner(&self) -> &Rc<EngineInner> {
        &self.realm.engine
    }

    /// Embedder state set with [`Realm::set_embedder`].
    pub fn embedder<T: Any>(&self) -> Option<Rc<T>> {
        self.realm.embedder.borrow().clone().and_then(|d| d.downcast::<T>().ok())
    }

    /// [`crate::Engine::drain_finalized`] from the post-callback hook of the
    /// outermost native callback (nesting depth 1): the callback's body has
    /// returned, no other native frame of this engine is on the stack, so
    /// the payload destructors run as they would after the task. `None`,
    /// nothing done, from a nested callback (an outer native body is
    /// suspended mid-way, with whatever it holds) or from Rust. Lets a long
    /// task that makes and drops wrappers by the million give their payloads
    /// (and what those hold) back before it ends.
    pub fn drain_finalized_in_outermost_callback(&self) -> Option<usize> {
        if crate::engine::callback_tls().depth.get() != 1 {
            return None;
        }
        Some(self.realm.engine.drain_finalized())
    }

    /// The realm's current event (`window.event`), if a listener call is
    /// running with one (see [`Scope::set_current_event`]).
    pub fn current_event(&self) -> Option<Value<'s>> {
        let v = self.realm.current_event.get();
        // SAFETY: a value of this VM the embedder keeps rooted while it is
        // set (the argument of the running listener call).
        (!v.is_null()).then(|| unsafe { Value::from_raw(self.ctx, v) })
    }

    /// Makes `event` the realm's current event and returns the previous one,
    /// which the caller puts back when the listener call it brackets returns
    /// (DOM "inner invoke"). The realm keeps the value raw and unrooted:
    /// `event` must be rooted by its caller (an argument of the call being
    /// made) for as long as it is set, and the previous value is rooted the
    /// same way by the call one level up.
    pub fn set_current_event(&self, event: Option<Value<'_>>) -> Option<Value<'s>> {
        let prev = self.realm.current_event.replace(event.map_or(ptr::null(), |v| v.raw));
        // SAFETY: as in `current_event`.
        (!prev.is_null()).then(|| unsafe { Value::from_raw(self.ctx, prev) })
    }

    /// Evaluates a static internal script using thread-cached `JSStringRef` atoms
    /// for both source and URL, avoiding re-allocating and copying the source per realm.
    pub fn eval_static(&self, source: &'static str, url: &'static str) -> JsResult<Value<'s>> {
        if self.realm.engine.bytecode_cache_for(source.len()).is_some() {
            return self.eval(source, Some(url), 1);
        }
        let tls = crate::engine::callback_tls();
        let _pool = crate::autorelease::Pool::new_with(tls);
        let _entry = crate::engine::EntryGuard::enter_with(self.ctx, tls);
        let src = crate::string::atom_raw(source);
        let js_url = crate::string::atom_raw(url);
        let mut exc = ptr::null();
        let v = unsafe { sys::JSEvaluateScript(self.ctx, src, ptr::null_mut(), js_url, 1, &mut exc) };
        crate::value::check_with(tls, self.ctx, exc)?;
        Ok(unsafe { Value::from_raw(self.ctx, v) })
    }

    /// Evaluates a classic script.
    pub fn eval(&self, source: &str, url: Option<&str>, line: i32) -> JsResult<Value<'s>> {
        let tls = crate::engine::callback_tls();
        let _pool = crate::autorelease::Pool::new_with(tls);
        let _entry = crate::engine::EntryGuard::enter_with(self.ctx, tls);
        let cache = self.realm.engine.bytecode_cache_for(source.len());
        let mut missed = None;
        if let Some(cache) = &cache {
            use crate::bytecode_cache::{CachedSource, Find, SourceKind};
            match cache.find(SourceKind::Classic, url.unwrap_or(""), &[source]) {
                Find::Hit(_, entry) => {
                    let url = url.map(JsString::new);
                    let cached = CachedSource::new(&entry, true);
                    let mut exc = ptr::null();
                    // SAFETY: a live context of this thread; `cached` is given
                    // to this one call, which releases its text.
                    let v = unsafe {
                        (cache.spi().evaluate)(
                            self.ctx,
                            &cached.raw,
                            ptr::null_mut(),
                            url.as_ref().map_or(ptr::null_mut(), |u| u.as_raw()),
                            line.max(1),
                            &mut exc,
                        )
                    };
                    check(self.ctx, exc)?;
                    return Ok(unsafe { Value::from_raw(self.ctx, v) });
                }
                Find::Miss(key) => missed = Some(key),
                Find::Skip => {}
            }
        }
        let src = JsString::new(source);
        let js_url = url.map(JsString::new);
        let mut exc = ptr::null();
        let v = unsafe {
            sys::JSEvaluateScript(
                self.ctx,
                src.as_raw(),
                ptr::null_mut(),
                js_url.as_ref().map_or(ptr::null(), |u| u.as_raw()),
                line.max(1),
                &mut exc,
            )
        };
        // A script that ran is written to the cache (one that threw may not
        // even parse).
        if let (Some(cache), Some(key), true) = (&cache, missed, exc.is_null()) {
            cache.submit(self.ctx, key, crate::bytecode_cache::SourceKind::Classic, url.unwrap_or(""), || source.to_owned());
        }
        check(self.ctx, exc)?;
        Ok(unsafe { Value::from_raw(self.ctx, v) })
    }

    /// The value `source` evaluates to in the engine's root context, made on
    /// the first call with `key` and the same value for every realm of the
    /// engine (the agent) after that. For state that the agent's realms
    /// share, such as the internal slots of objects that script implements
    /// per realm: an object made in a page's realm would keep that realm
    /// alive, one made in the root context lives as long as the engine.
    /// `source` must not depend on the realm asking.
    pub fn agent_value(&self, key: &'static str, source: &str) -> JsResult<Value<'s>> {
        let engine = self.engine_inner();
        if let Some(v) = engine.agent_values.borrow().get(key) {
            return Ok(v.get(self));
        }
        let root = engine.root_ctx();
        let src = JsString::new(source);
        let mut exc = ptr::null();
        // SAFETY: the engine's root context, alive while the engine is; a
        // value of its VM is usable in every context of the VM.
        let v = unsafe { sys::JSEvaluateScript(root, src.as_raw(), ptr::null_mut(), ptr::null(), 1, &mut exc) };
        check(root, exc)?;
        // SAFETY: `v` is a live value of this engine, just made.
        let held = unsafe { crate::Persistent::from_raw(root, v) }.ok_or(JsError::Type("no engine".into()))?;
        engine.agent_values.borrow_mut().insert(key, held);
        Ok(unsafe { Value::from_raw(self.ctx, v) })
    }

    /// Parses without running; returns the SyntaxError on failure.
    pub fn check_syntax(&self, source: &str, url: Option<&str>) -> JsResult<()> {
        let src = JsString::new(source);
        let url = url.map(JsString::new);
        let mut exc = ptr::null();
        unsafe {
            sys::JSCheckScriptSyntax(
                self.ctx,
                src.as_raw(),
                url.as_ref().map_or(ptr::null(), |u| u.as_raw()),
                1,
                &mut exc,
            )
        };
        check(self.ctx, exc)
    }

    /// Merges an import map (`<script type="importmap">` text) into the realm's
    /// map; `base` is the document base URL. Returns the warnings about ignored
    /// entries, or an error for a map that is invalid as a whole. Realms that
    /// never add one resolve specifiers without consulting a map.
    pub fn add_import_map(&self, source: &str, base: &str) -> JsResult<Vec<String>> {
        if !self.realm.engine.caps.import_maps {
            return Err(JsError::Unsupported(&"import maps (patched JavaScriptCore)"));
        }
        let mut messages: sys::JSStringRef = ptr::null();
        // SAFETY: the slices outlive the call, which copies them; `messages` comes back owned.
        let merged = unsafe {
            sys::modules::pyro_jsc_import_map_add(
                self.realm.global_ctx()?,
                source.as_ptr().cast(),
                source.len(),
                base.as_ptr().cast(),
                base.len(),
                &mut messages,
            )
        } == 1;
        let messages =
            if messages.is_null() { String::new() } else { unsafe { JsString::from_raw_owned(messages) }.to_string() };
        if !merged {
            return Err(JsError::Type(format!("Invalid import map: {messages}").into()));
        }
        self.realm.has_import_map.set(true);
        Ok(messages.lines().map(str::to_owned).collect())
    }

    /// Whether at least one import map has been registered in this realm.
    pub fn has_import_map(&self) -> bool {
        self.realm.has_import_map.get()
    }

    /// Records a `(serialized_base_url, resolved_url)` pair in this realm's
    /// resolved-module set.
    pub fn record_resolved_module(&self, base_url: String, resolved_url: String) {
        let mut resolved = self.realm.resolved_modules.borrow_mut();
        let entry = (base_url, resolved_url);
        if !resolved.contains(&entry) {
            resolved.push(entry);
        }
    }

    /// Returns `(serialized_base_url, resolved_url)` pairs for modules resolved
    /// in this realm so far.
    pub fn resolved_modules(&self) -> Vec<(String, String)> {
        self.realm.resolved_modules.borrow().clone()
    }

    /// Reports `message` as `console.warn` would, without running page code.
    pub fn console_warn(&self, message: &str) {
        if let Some(h) = self.realm.engine.hooks() {
            h.console_api(&self.realm(), ConsoleLevel::Warning, &[self.string(message)]);
        }
    }

    /// The registry identity of an inline module script whose base URL is
    /// `base` (the document base URL when it was prepared), for
    /// [`Scope::eval_module`] and [`Scope::load_module_graph`]; `tag` tells
    /// the realm's inline scripts apart. JSC evaluates an identity once, so
    /// each script needs its own, while its `import.meta.url`, the referrer
    /// its specifiers resolve against (import map scopes included) and its
    /// stack frames are `base`, fragment and all. With patch 0038 the
    /// identity is no URL (it starts with U+0001, which a resolved URL
    /// never holds), registered with its base, so no fetched module can be
    /// named like it. Without it, `<base without fragment>#inline-module-<tag>`.
    pub fn inline_module_identity(&self, base: &str, tag: &str) -> String {
        let identity = format!("\u{1}inline-module-{tag} {base}");
        let registered = match self.realm.global_ctx() {
            // SAFETY: a live context of this thread; the slices outlive the call, which copies them.
            Ok(ctx) => unsafe {
                sys::modules::pyro_jsc_inline_module_base_set(
                    ctx,
                    identity.as_ptr().cast(),
                    identity.len(),
                    base.as_ptr().cast(),
                    base.len(),
                ) == 1
            },
            Err(_) => false,
        };
        if registered {
            self.realm.inline_module_bases.borrow_mut().insert(identity.clone(), base.to_owned());
            return identity;
        }
        format!("{}#inline-module-{tag}", base.split('#').next().unwrap_or(base))
    }

    /// Evaluates a module script; returns its evaluation promise. Imports go
    /// through the realm's [`ModuleFetcher`].
    ///
    /// JSC's module registry is keyed by URL: a URL evaluated once is not
    /// evaluated again, so inline module scripts need distinct identities
    /// ([`Scope::inline_module_identity`]).
    pub fn eval_module(&self, source: &str, url: &str) -> JsResult<Value<'s>> {
        if !self.realm.engine.caps.modules {
            return Err(JsError::Unsupported(&"ES modules (JSScript module SPI)"));
        }
        let _pool = crate::autorelease::Pool::new();
        self.realm.inline_modules.borrow_mut().insert(url.to_string(), source.to_string());
        // Module top-level code runs with this realm as the entry realm (as
        // classic scripts do), e.g. for postMessage's incumbent window.
        let _entry = crate::engine::EntryGuard::enter(self.ctx);
        let mut err: sys::JSStringRef = ptr::null();
        let source_with_url = module_source_with_url(source, url);
        let v = unsafe {
            sys::modules::pyro_jsc_module_evaluate(
                self.realm.global_ctx()?,
                source_with_url.as_ptr().cast(),
                source_with_url.len(),
                url.as_ptr().cast(),
                url.len(),
                &mut err,
            )
        };
        if v.is_null() {
            let msg = if err.is_null() {
                "module evaluation failed".to_string()
            } else {
                unsafe { JsString::from_raw_owned(err) }.to_string()
            };
            return Err(JsError::Type(msg.into()));
        }
        Ok(unsafe { Value::from_raw(self.ctx, v) })
    }

    /// A WindowProxy of this realm for a Window it reaches through native
    /// functions (helpers.js `windowProxy`): `target()` answers the
    /// Window's global object when same origin, null while there is none
    /// (`stand_in`'s members and the proxy's own expandos answer), the
    /// Window's origin (a string) when cross origin; `child(key)` a child
    /// window by index or target name as this realm may see it cross origin
    /// (undefined for none); `deny(name)` throws the SecurityError of a
    /// cross-origin access. Every WindowProxy internal method follows HTML
    /// (CrossOriginProperties and child windows cross origin, a cross-origin
    /// Location, what is handed out kept per origin). `stand_in` and the
    /// Window are never handed to page code through it.
    pub fn refuse_private_elements(&self, object: Object<'_>) {
        if let Some(refuse) = sys::spi::get().refuse_private_elements {
            // SAFETY: `self.ctx` and `object.raw` are live in this scope.
            unsafe { refuse(self.ctx, object.raw) };
        }
    }

    pub fn window_proxy(
        &self,
        stand_in: Object<'_>,
        target: Object<'_>,
        child: Object<'_>,
        deny: Object<'_>,
    ) -> JsResult<Object<'s>> {
        let make = self.realm.cached_helper(self, "windowProxy")?;
        let no_private = self.function("", |s, _, a| {
            if let Some(obj) = a.get(0).as_object() {
                s.refuse_private_elements(obj);
            }
            Ok(s.undefined())
        })?;
        let proxy = make
            .call(None, &[stand_in.value(), target.value(), child.value(), deny.value(), self.coop_flag(), no_private.value()])?
            .as_object()
            .ok_or_else(|| JsError::Type("windowProxy made no object".into()))?;
        self.refuse_private_elements(proxy);
        self.realm.has_popup_proxies.set(true);
        self.realm.engine.has_popup_proxies.set(true);
        Ok(proxy)
    }

    /// A WindowProxy of this realm for a Window of another origin it reaches through a frame
    /// (helpers.js `crossOriginWindow`): `stand_in` answers HTML's CrossOriginProperties by name
    /// and the child windows by index; the proxy hands out functions of this realm made once per
    /// proxy, a cross-origin Location, null as its prototype, and throws a SecurityError for
    /// anything else. `stand_in` is never handed to page code through it.
    pub fn cross_origin_window(&self, stand_in: Object<'_>) -> JsResult<Object<'s>> {
        self.cross_origin_window_inner(stand_in, None)
    }

    /// Like [`Scope::cross_origin_window`], binding `outer_proxy` as the expected receiver
    /// (`this` for `location` setter) when a `JSGlobalProxy` delegates cross-origin accesses.
    pub fn cross_origin_window_for(
        &self,
        stand_in: Object<'_>,
        outer_proxy: Object<'_>,
    ) -> JsResult<Object<'s>> {
        self.cross_origin_window_inner(stand_in, Some(outer_proxy))
    }

    fn cross_origin_window_inner(
        &self,
        stand_in: Object<'_>,
        outer_proxy: Option<Object<'_>>,
    ) -> JsResult<Object<'s>> {
        let make = self.realm.cached_helper(self, "crossOriginWindow")?;
        let no_private = self.function("", |s, _, a| {
            if let Some(obj) = a.get(0).as_object() {
                s.refuse_private_elements(obj);
            }
            Ok(s.undefined())
        })?;
        let outer = outer_proxy.map(|o| o.value()).unwrap_or_else(|| self.undefined());
        let proxy = make
            .call(None, &[stand_in.value(), self.coop_flag(), no_private.value(), outer])?
            .as_object()
            .ok_or_else(|| JsError::Type("crossOriginWindow made no object".into()))?;
        self.refuse_private_elements(proxy);
        self.realm.has_cross_origin_windows.set(true);
        self.realm.engine.has_cross_origin_windows.set(true);
        Ok(proxy)
    }

    /// The engine's COOP reporting flag (an array `[on]` shared by every realm, see
    /// [`crate::set_coop_reporting`]) that the WindowProxy helpers read before reporting an access.
    fn coop_flag(&self) -> Value<'s> {
        // SAFETY: the flag is a live array of this VM, protected for the engine's lifetime.
        unsafe { Value::from_raw(self.ctx, self.engine_inner().coop_flag() as sys::JSValueRef) }
    }

    /// The accessible global behind a popup WindowProxy created by this
    /// realm. Uses the same live target check as property access. An
    /// ordinary object, an author-created proxy, a cross-origin popup or a
    /// closed popup has no result. Does not invoke author property traps.
    pub fn accessible_popup_window(&self, object: Object<'_>) -> JsResult<Option<Object<'s>>> {
        if !self.realm.has_popup_proxies.get() {
            return Ok(None);
        }
        let get = self.realm.cached_helper(self, "accessiblePopupWindow")?;
        Ok(get.call(None, &[self.rehome_object(object).value()])?.as_object())
    }

    /// Whether `object` is a cross-origin WindowProxy made by [`Scope::cross_origin_window`] in this
    /// realm. Runs no author script (a Proxy of the helpers' own is only looked up in a WeakMap). When
    /// the helper cannot answer it says yes: callers use this to REFUSE, so they fail closed.
    pub fn is_cross_origin_window(&self, object: Object<'_>) -> bool {
        if !self.realm.has_cross_origin_windows.get() {
            return false;
        }
        self.helper_says("isCrossOriginWindow", object)
    }

    /// Whether `object` is a cross-origin `WindowProxy` (either a `crossOriginWindow`
    /// proxy, an inaccessible popup proxy, or a `JSGlobalProxy` that delegates cross-origin).
    pub fn is_cross_origin_window_proxy(&self, object: Object<'_>) -> bool {
        unsafe { crate::class::is_cross_origin_window_proxy(self, object.raw) }
    }

    /// Whether `object` is a popup handle the helpers made in this realm (`window.open`'s result),
    /// whether the popup is still accessible or not: [`Scope::accessible_popup_window`] tells. Fails
    /// closed like [`Scope::is_cross_origin_window`].
    pub fn is_popup_window_proxy(&self, object: Object<'_>) -> bool {
        if !self.realm.has_popup_proxies.get() {
            return false;
        }
        self.helper_says("isPopupWindowProxy", object)
    }

    fn helper_says(&self, name: &'static str, object: Object<'_>) -> bool {
        let Ok(is) = self.realm.cached_helper(self, name) else { return true };
        is.call(None, &[self.rehome_object(object).value()]).map_or(true, |v| v.to_bool())
    }

    /// Whether this JavaScriptCore runs a module script in HTML's two steps
    /// ([`Scope::load_module_graph`], [`Scope::link_and_evaluate_module`];
    /// patch 0037).
    pub fn has_module_phases() -> bool {
        // SAFETY: plain capability probe without arguments.
        unsafe { sys::modules::pyro_jsc_module_phases_available() == 1 }
    }

    /// HTML "fetch a module script graph" for the module script `source`
    /// at `url` (registered as [`Scope::eval_module`] registers it): its
    /// static imports are fetched through the realm's [`ModuleFetcher`] and
    /// the graph parsed; nothing runs. Returns a promise that fulfills when
    /// the graph is ready for [`Scope::link_and_evaluate_module`] and
    /// rejects with the failure (a fetch's TypeError, a SyntaxError). `None`
    /// without [`Scope::has_module_phases`].
    pub fn load_module_graph(&self, source: &str, url: &str) -> JsResult<Option<Value<'s>>> {
        if !self.realm.engine.caps.modules || !Self::has_module_phases() {
            return Ok(None);
        }
        self.realm.inline_modules.borrow_mut().insert(url.to_string(), source.to_string());
        let _entry = crate::engine::EntryGuard::enter(self.ctx);
        let mut err: sys::JSStringRef = ptr::null();
        let v = unsafe {
            sys::modules::pyro_jsc_module_load(self.realm.global_ctx()?, url.as_ptr().cast(), url.len(), &mut err)
        };
        if v.is_null() {
            let msg = if err.is_null() {
                "module loading failed".to_string()
            } else {
                unsafe { JsString::from_raw_owned(err) }.to_string()
            };
            return Err(JsError::Type(msg.into()));
        }
        Ok(Some(unsafe { Value::from_raw(self.ctx, v) }))
    }

    /// [`Scope::load_module_graph`] for a module already in the registry (requested as another
    /// graph's import): the promise of its graph, shared with the load in progress, which fulfills
    /// once the module and its imports are fetched and parsed and rejects with the failure. `None`
    /// without [`Scope::has_module_phases`].
    pub fn load_registered_module_graph(&self, url: &str) -> JsResult<Option<Value<'s>>> {
        if !self.realm.engine.caps.modules || !Self::has_module_phases() {
            return Ok(None);
        }
        let _entry = crate::engine::EntryGuard::enter(self.ctx);
        let mut err: sys::JSStringRef = ptr::null();
        let v = unsafe {
            sys::modules::pyro_jsc_module_load(self.realm.global_ctx()?, url.as_ptr().cast(), url.len(), &mut err)
        };
        if v.is_null() {
            let msg = if err.is_null() {
                "module loading failed".to_string()
            } else {
                unsafe { JsString::from_raw_owned(err) }.to_string()
            };
            return Err(JsError::Type(msg.into()));
        }
        Ok(Some(unsafe { Value::from_raw(self.ctx, v) }))
    }

    /// HTML "run a module script" for the graph [`Scope::load_module_graph`]
    /// fetched for `url`: links and evaluates it with this realm as the
    /// entry realm and returns the evaluation promise (pending on a
    /// top-level await, rejected by an evaluation error), or the link error
    /// (or a parse error of the graph) as `Err`.
    pub fn link_and_evaluate_module(&self, url: &str) -> JsResult<Value<'s>> {
        let _entry = crate::engine::EntryGuard::enter(self.ctx);
        let mut exc: sys::JSValueRef = ptr::null();
        let v = unsafe {
            sys::modules::pyro_jsc_module_link_evaluate(self.realm.global_ctx()?, url.as_ptr().cast(), url.len(), &mut exc)
        };
        if v.is_null() {
            check(self.ctx, exc)?;
            return Err(JsError::Type("module evaluation failed".into()));
        }
        Ok(unsafe { Value::from_raw(self.ctx, v) })
    }

    /// Records `error`, which a module script's evaluation (or linking) threw and which was
    /// reported, as a module's cached [[EvaluationError]]: the engine rejects a later graph load
    /// that reaches the module with this same value ([`Scope::is_module_evaluation_error`]). An
    /// object is held weakly; a primitive is not recorded.
    pub fn note_module_evaluation_error(&self, error: Value<'_>) {
        if let Ok(note) = self.realm.cached_helper(self, "noteModuleEvaluationError") {
            let _ = note.call(None, &[error]);
        }
    }

    /// Whether `error` is an object [`Scope::note_module_evaluation_error`] recorded.
    pub fn is_module_evaluation_error(&self, error: Value<'_>) -> bool {
        self.realm
            .cached_helper(self, "isModuleEvaluationError")
            .and_then(|is| is.call(None, &[error]))
            .is_ok_and(|v| v.to_bool())
    }

    /// Calls `function_source` (a function expression) with `this` and `args`;
    /// the shape of CDP `Runtime.callFunctionOn`.
    pub fn call_function(
        &self,
        function_source: &str,
        this: Option<Value<'_>>,
        args: &[Value<'_>],
    ) -> JsResult<Value<'s>> {
        let f = self.function_for_source(function_source)?;
        match this {
            Some(t) if !t.is_object() => {
                // Primitive receivers: route through Function.prototype.call.
                let call = self.realm.helper(self, "callWith")?;
                let mut all = Vec::with_capacity(args.len() + 2);
                all.push(f.value());
                all.push(t);
                all.extend_from_slice(args);
                call.call(None, &all)
            }
            Some(t) => f.call(t.as_object(), args),
            None => f.call(None, args),
        }
    }

    /// [`Scope::call_function`] with arguments in a [`crate::RootedVec`]
    /// (CDP `callFunctionOn` converts arguments one by one; each conversion can
    /// trigger GC, so they must be rooted, not kept in a `Vec<Value>`).
    /// The function object for `function_source`, compiled once per realm
    /// and source text. The same object is returned on later calls: its
    /// identity and expando properties persist, which inspector clients do
    /// not observe. Bounded; a full cache is emptied.
    fn function_for_source(&self, function_source: &str) -> JsResult<Object<'s>> {
        use std::hash::{Hash, Hasher};
        const MAX_CACHED: usize = 512;
        // Fx: hashing a 38 KB declaration with SipHash costs ~40 us.
        let mut hasher = rustc_hash::FxHasher::default();
        function_source.hash(&mut hasher);
        let key = hasher.finish();
        if let Some((source, f)) = self.realm.fn_cache.borrow().get(&key) {
            if source == function_source {
                if let Some(o) = f.get(self).as_object() {
                    return Ok(o);
                }
            }
        }
        let f = self.eval(&format!("({function_source}\n)"), None, 1)?;
        let f = f
            .as_object()
            .filter(|o| o.is_function())
            .ok_or_else(|| JsError::Type("Given expression does not evaluate to a function".into()))?;
        // A lingering realm adds no root: the function would keep its global.
        if self.realm.is_lingering() {
            return Ok(f);
        }
        let mut cache = self.realm.fn_cache.borrow_mut();
        if cache.len() >= MAX_CACHED {
            cache.clear();
        }
        cache.insert(key, (function_source.to_owned(), Persistent::new(self, f.value())));
        Ok(f)
    }

    pub fn call_function_rooted(
        &self,
        function_source: &str,
        this: Option<&Persistent>,
        args: &crate::RootedVec,
    ) -> JsResult<Value<'s>> {
        let f = self.function_for_source(function_source)?;
        self.invoke_function_rooted(f, this, args)
    }

    /// Compiles `function_source` via the cached function cache and invokes it with zero
    /// arguments. Returns `None` if `function_source` does not compile as a single function
    /// expression (so the caller can fall back to `eval` without double-executing runtime throws).
    pub fn try_call_iife(&self, function_source: &str) -> Option<JsResult<Value<'s>>> {
        let f = self.function_for_source(function_source).ok()?;
        Some(self.invoke_function_rooted(f, None, &crate::RootedVec::new()))
    }

    /// [`Scope::call_function_rooted`] keyed by raw JSON string literal `raw_key`,
    /// decoding `raw_key` via `decode` only on a cache miss.
    pub fn call_function_rooted_raw<E>(
        &self,
        raw_key: &str,
        decode: impl FnOnce() -> Result<String, E>,
        this: Option<&Persistent>,
        args: &crate::RootedVec,
    ) -> Result<JsResult<Value<'s>>, E> {
        use std::hash::{Hash, Hasher};
        const MAX_CACHED: usize = 512;
        let mut hasher = rustc_hash::FxHasher::default();
        raw_key.hash(&mut hasher);
        let key = hasher.finish();
        if let Some((source, f)) = self.realm.fn_cache.borrow().get(&key) {
            if source == raw_key {
                if let Some(o) = f.get(self).as_object() {
                    return Ok(self.invoke_function_rooted(o, this, args));
                }
            }
        }
        let function_source = decode()?;
        let f = match self.eval(&format!("({function_source}\n)"), None, 1) {
            Ok(v) => v,
            Err(e) => return Ok(Err(e)),
        };
        let Some(f) = f.as_object().filter(|o| o.is_function()) else {
            return Ok(Err(JsError::Type("Given expression does not evaluate to a function".into())));
        };
        if !self.realm.is_lingering() {
            let mut cache = self.realm.fn_cache.borrow_mut();
            if cache.len() >= MAX_CACHED {
                cache.clear();
            }
            cache.insert(key, (raw_key.to_owned(), Persistent::new(self, f.value())));
        }
        Ok(self.invoke_function_rooted(f, this, args))
    }

    fn invoke_function_rooted(
        &self,
        f: Object<'s>,
        this: Option<&Persistent>,
        args: &crate::RootedVec,
    ) -> JsResult<Value<'s>> {
        let this_v = this.map(|p| p.get(self));
        match this_v {
            Some(t) if !t.is_object() => {
                let call = self.realm.helper(self, "callWith")?;
                let mut all = crate::RootedVec::new();
                all.push(self, f.value());
                all.push(self, t);
                for v in args.iter(self) {
                    all.push(self, v);
                }
                call.call_rooted(None, &all)
            }
            Some(t) => f.call_rooted(t.as_object(), args),
            None => f.call_rooted(None, args),
        }
    }

    /// Invoke a WebIDL callback with undefined as its this value and no
    /// arguments. JavaScriptCore's C API substitutes the global for a null
    /// object receiver; the realm's intrinsic Reflect.apply preserves undefined.
    pub fn invoke_callback(&self, callback: Object<'_>) -> JsResult<Value<'s>> {
        let call = self.realm.cached_helper(self, "callWith")?;
        call.call(None, &[callback.value(), self.undefined()])
    }

    /// A function's own `name` as a data property (`""` for an accessor, a Proxy or no function):
    /// no page script runs to read it.
    pub fn function_name(&self, f: Object<'_>) -> String {
        if !f.is_function() || f.value().has_proxy_target().unwrap_or(false) {
            return String::new();
        }
        let Ok(helper) = self.realm.cached_helper(self, "functionName") else { return String::new() };
        helper.call(None, &[f.value()]).ok().and_then(|v| v.as_string()).unwrap_or_default()
    }

    /// The interface name of a host object (`XMLHttpRequest`, `MessagePort`, `Window`), `""` for
    /// a Proxy or when none is found; no page script runs to read it.
    pub fn interface_name(&self, o: Object<'_>) -> String {
        if o.value().has_proxy_target().unwrap_or(false) {
            return String::new();
        }
        let Ok(helper) = self.realm.cached_helper(self, "interfaceName") else { return String::new() };
        helper.call(None, &[o.value()]).ok().and_then(|v| v.as_string()).unwrap_or_default()
    }

    /// Runs `f` inside a JavaScript frame (a helper calls it), so the
    /// microtasks the callbacks it invokes queue run when the frame returns,
    /// not after each callback (JavaScriptCore performs a checkpoint when the
    /// outermost call returns). HTML "report the error" fires every `error`
    /// listener before the checkpoint.
    pub fn in_script_frame<R: 'static>(&self, f: impl for<'a> FnOnce(&Scope<'a>) -> R + 'static) -> JsResult<R> {
        let f = std::cell::RefCell::new(Some(f));
        let out: std::rc::Rc<std::cell::RefCell<Option<R>>> = std::rc::Rc::default();
        let slot = out.clone();
        let native = self.function("", move |s, _this, _a| {
            if let Some(f) = f.borrow_mut().take() {
                *slot.borrow_mut() = Some(f(s));
            }
            Ok(s.undefined())
        })?;
        let called = self.invoke_callback(native);
        let result = out.borrow_mut().take();
        match (result, called) {
            (Some(r), _) => Ok(r),
            (None, Err(e)) => Err(e),
            (None, Ok(_)) => Err(JsError::Type("in_script_frame: the callback did not run".into())),
        }
    }

    /// Creates a function backed by a Rust closure (may capture state).
    pub fn function(
        &self,
        name: &str,
        f: impl for<'a> Fn(&Scope<'a>, Value<'a>, Args<'a>) -> JsResult<Value<'a>> + 'static,
    ) -> JsResult<Object<'s>> {
        let h = class::new_closure_payload(&self.realm.engine, self.realm, f);
        let obj = unsafe { sys::JSObjectMake(self.ctx, class::closure_class(), h as *mut c_void) };
        let nm = self.string(name);
        // Define `name` BEFORE setting `Function.prototype` (whose own `name` is
        // non-writable, which would block `JSObjectSetProperty`), avoiding a JS VM
        // entry to `Object.defineProperty`.
        let attrs = sys::kJSPropertyAttributeReadOnly | sys::kJSPropertyAttributeDontEnum;
        let mut exc = ptr::null();
        unsafe {
            sys::JSObjectSetProperty(self.ctx, obj, crate::string::atom_raw("name"), nm.raw, attrs, &mut exc);
            if let Some(p) = self.function_prototype()? {
                sys::JSObjectSetPrototype(self.ctx, obj, p.raw);
            }
            Ok(Object::from_raw(self.ctx, obj))
        }
    }

    /// Defines the own `length` property on a closure created with [`Self::function`].
    pub fn set_function_length(&self, f: Object<'_>, len: u32) -> JsResult<()> {
        let len_val = self.number(f64::from(len));
        let _ = self.realm.cached_helper(self, "setLength")?.call(None, &[f.value(), len_val])?;
        Ok(())
    }

    /// The realm's own `Function.prototype` (%Function.prototype%), kept
    /// from realm creation until disposal: what native functions get,
    /// whatever page script did to the global `Function` since. A disposed
    /// realm reads the global's.
    #[inline]
    fn function_prototype(&self) -> JsResult<Option<Value<'s>>> {
        let p = self.realm.function_proto.get();
        if !p.is_null() {
            // SAFETY: kept alive by `self.realm.helpers` (`H._intrinsics`) until dispose.
            return Ok(Some(unsafe { Value::from_raw(self.ctx, p) }));
        }
        Ok(self.global().get_atom("Function")?.as_object().and_then(|f| f.get_atom("prototype").ok()))
    }

    /// Defines `name` on the global (not enumerable) as a function taking one
    /// string, reported to [`EngineHooks::binding_called`] (CDP
    /// `Runtime.addBinding`).
    pub fn install_binding(&self, name: &str) -> JsResult<()> {
        let binding = name.to_owned();
        let f = self.function(name, move |scope, _this, args| {
            let payload = match (args.len(), args.get(0).as_string()) {
                (1, Some(payload)) => payload,
                _ => return Err(JsError::Type("Invalid arguments: should be exactly one string.".into())),
            };
            if let Some(hooks) = scope.realm.engine.hooks() {
                hooks.binding_called(&scope.realm(), &binding, &payload);
            }
            Ok(scope.undefined())
        })?;
        self.global().set_with(&JsString::new(name), f.value(), sys::kJSPropertyAttributeDontEnum)
    }

    /// `new Promise` with externally controlled settlement.
    pub fn deferred(&self) -> JsResult<Deferred> {
        let mut resolve: sys::JSObjectRef = ptr::null_mut();
        let mut reject: sys::JSObjectRef = ptr::null_mut();
        let mut exc = ptr::null();
        let p = unsafe { sys::JSObjectMakeDeferredPromise(self.ctx, &mut resolve, &mut reject, &mut exc) };
        check(self.ctx, exc)?;
        unsafe {
            Ok(Deferred {
                promise: Persistent::new(self, Value::from_raw(self.ctx, p as sys::JSValueRef)),
                resolve: Persistent::new(self, Value::from_raw(self.ctx, resolve as sys::JSValueRef)),
                reject: Persistent::new(self, Value::from_raw(self.ctx, reject as sys::JSValueRef)),
            })
        }
    }

    /// Creates a lightweight native callback without setting `Function.prototype`
    /// or `name`, for internal reactions (e.g. `Scope::then`) that never escape
    /// to page script.
    fn internal_callback(
        &self,
        f: impl for<'a> Fn(&Scope<'a>, Value<'a>, Args<'a>) -> JsResult<Value<'a>> + 'static,
    ) -> Object<'s> {
        let h = class::new_closure_payload(&self.realm.engine, self.realm, f);
        let obj = unsafe { sys::JSObjectMake(self.ctx, class::closure_class(), h as *mut c_void) };
        unsafe { Object::from_raw(self.ctx, obj) }
    }

    /// `Promise.resolve(value).then(on_fulfilled, on_rejected)` with native
    /// reactions (run as microtasks). Uses the realm's original `Promise`.
    /// An undefined value uses a private settled promise whose constructor
    /// cannot be replaced, so native scheduling never invokes author species.
    pub fn then(
        &self,
        value: Value<'_>,
        on_fulfilled: impl for<'a> FnOnce(&Scope<'a>, Value<'a>) + 'static,
        on_rejected: impl for<'a> FnOnce(&Scope<'a>, Value<'a>) + 'static,
    ) -> JsResult<()> {
        let ok = RefCell::new(Some(on_fulfilled));
        let fok = self.internal_callback(move |s, _this, a| {
            if let Some(f) = ok.borrow_mut().take() {
                f(s, a.get(0));
            }
            Ok(s.undefined())
        });
        // `value === undefined` attaches to `microtaskSeed` (already fulfilled),
        // so `on_rejected` can never fire: skip allocating a second closure/JSObject.
        let ferr_v = if value.is_undefined() {
            drop(on_rejected);
            self.undefined()
        } else {
            let err = RefCell::new(Some(on_rejected));
            self.internal_callback(move |s, _this, a| {
                if let Some(f) = err.borrow_mut().take() {
                    f(s, a.get(0));
                }
                Ok(s.undefined())
            })
            .value()
        };
        let then_raw = self.realm.then_helper.get();
        let then_fn = if !then_raw.is_null() {
            // SAFETY: kept alive by `self.realm.helpers` (`H._intrinsics`) until dispose.
            unsafe { Object::from_raw(self.ctx, then_raw) }
        } else {
            self.realm.cached_helper(self, "then")?
        };
        then_fn.call(None, &[value, fok.value(), ferr_v])?;
        Ok(())
    }

    // -- conversions ------------------------------------------------------

    /// WebIDL `sequence<T>` conversion of `value`: iterates it with its own
    /// iterator protocol (arrays included, so overridden `@@iterator`s and
    /// holes are honoured) and returns the yielded values as a fresh array
    /// of this realm. `what` names the operation in the TypeError for
    /// non-iterable values (https://webidl.spec.whatwg.org/#es-sequence).
    pub fn sequence(&self, value: Value<'_>, what: &str) -> JsResult<Object<'s>> {
        let seq = self.realm.cached_helper(self, "sequence")?.call(None, &[value, self.string(what)])?;
        seq.as_object().ok_or_else(|| JsError::Type("sequence conversion produced no array".into()))
    }

    /// WebIDL sequence conversion with observable per-item conversions.
    pub fn convert_sequence<T: 'static>(
        &self,
        value: Value<'_>,
        what: &str,
        convert: impl for<'a> Fn(&Scope<'a>, Value<'a>) -> JsResult<T> + 'static,
    ) -> JsResult<Vec<T>> {
        let values = Rc::new(RefCell::new(Vec::new()));
        let output = values.clone();
        let item = self.internal_callback(move |s, _, args| {
            let converted = convert(s, args.get(0))?;
            output.borrow_mut().push(converted);
            Ok(s.undefined())
        });
        self.realm.cached_helper(self, "sequence")?.call(None, &[value, self.string(what), item.value()])?;
        let converted = std::mem::take(&mut *values.borrow_mut());
        Ok(converted)
    }

    // -- host objects ------------------------------------------------------

    /// Returns the wrapper for `data`, reusing the existing one for `key` in this
    /// realm (in which case `data` is dropped).
    pub fn wrap<C: JsClass>(&self, data: C::Data, key: Option<IdentityKey>) -> JsResult<Object<'s>> {
        if let Some(k) = key.filter(|k| !k.is_owned()) {
            if let Some(o) = self.lookup_identity(k) {
                return Ok(o);
            }
        }
        self.wrap_fresh::<C>(data, key)
    }

    #[inline]
    fn lookup_wrap_cache(&self, ty: TypeId) -> Option<WrapCacheEntry> {
        // SAFETY: `!Send`, single-threaded; this shared ref does not escape.
        let entries = unsafe { &*self.realm.wrap_cache.get() };
        for entry in entries {
            if entry.ty == ty {
                return Some(*entry);
            }
        }
        None
    }

    #[inline]
    fn insert_wrap_cache(&self, entry: WrapCacheEntry) {
        // SAFETY: `!Send`, single-threaded; no references escape.
        let entries = unsafe { &mut *self.realm.wrap_cache.get() };
        for slot in entries.iter_mut() {
            if slot.ty == entry.ty {
                *slot = entry;
                return;
            }
        }
        let idx = self.realm.wrap_cache_next.get();
        entries[idx] = entry;
        self.realm.wrap_cache_next.set((idx + 1) & (WRAP_CACHE_SIZE - 1));
    }

    /// Creates a wrapper for a freshly created host object whose `key` is known
    /// not to exist in this realm's identity map yet (skips `lookup_identity`).
    pub fn wrap_fresh<C: JsClass>(&self, data: C::Data, key: Option<IdentityKey>) -> JsResult<Object<'s>> {
        if let Some(cached) = self.lookup_wrap_cache(TypeId::of::<C>()) {
            let wp = if !cached.shape.is_null() && cached.shape != NO_SHAPE {
                WrapperProto::Shape(cached.shape)
            } else {
                // SAFETY: kept alive by the realm's protected prototype list until dispose.
                WrapperProto::Value(unsafe { Value::from_raw(self.ctx, cached.proto) })
            };
            return self.make_wrapper_with_info::<C>(cached.id, cached.info, data, key, wp);
        }
        let (id, info) = self.class_id_and_info::<C>()?;
        // A shape is asked for once the class was populated in this realm.
        let shape = self.shape_entry(id);
        if !shape.is_null() && shape != NO_SHAPE {
            self.insert_wrap_cache(WrapCacheEntry {
                ty: TypeId::of::<C>(),
                id,
                info,
                shape,
                proto: ptr::null(),
                ctor: ptr::null_mut(),
            });
            return self.make_wrapper_with_info::<C>(id, info, data, key, WrapperProto::Shape(shape));
        }
        populate_class(self, id)?;
        let proto = self.proto(id)?;
        let made = match shape.is_null().then(|| self.make_shape(id, proto)).flatten() {
            Some(shape) => {
                self.insert_wrap_cache(WrapCacheEntry {
                    ty: TypeId::of::<C>(),
                    id,
                    info,
                    shape,
                    proto: proto.raw,
                    ctor: ptr::null_mut(),
                });
                WrapperProto::Shape(shape)
            }
            None => {
                self.insert_wrap_cache(WrapCacheEntry {
                    ty: TypeId::of::<C>(),
                    id,
                    info,
                    shape: NO_SHAPE,
                    proto: proto.raw,
                    ctor: ptr::null_mut(),
                });
                WrapperProto::Value(proto)
            }
        };
        self.make_wrapper_with_info::<C>(id, info, data, key, made)
    }

    /// Creates an owned tracked wrapper (as [`Scope::wrap`] with
    /// [`IdentityKey::OWNED`] or [`IdentityKey::OWNED_KEPT`]) and invokes
    /// `on_ref` with the newly allocated payload and its [`WrapperRef`] before
    /// returning the wrapper. Avoids the extra `JSObjectGetPrivate` and brand
    /// checks of `wrapper_ref` + `unwrap_rooted`.
    pub fn wrap_tracked_with<C: JsClass>(
        &self,
        data: C::Data,
        kept: bool,
        on_ref: impl FnOnce(&C::Data, WrapperRef),
    ) -> JsResult<Object<'s>> {
        if let Some(cached) = self.lookup_wrap_cache(TypeId::of::<C>()) {
            if !cached.shape.is_null() && cached.shape != NO_SHAPE {
                return self.make_tracked_wrapper_with_info::<C>(
                    cached.id,
                    cached.info,
                    data,
                    kept,
                    WrapperProto::Shape(cached.shape),
                    on_ref,
                );
            }
        }
        let (id, info) = self.class_id_and_info::<C>()?;
        let shape = self.shape_entry(id);
        if !shape.is_null() && shape != NO_SHAPE {
            self.insert_wrap_cache(WrapCacheEntry {
                ty: TypeId::of::<C>(),
                id,
                info,
                shape,
                proto: ptr::null(),
                ctor: ptr::null_mut(),
            });
            return self.make_tracked_wrapper_with_info::<C>(id, info, data, kept, WrapperProto::Shape(shape), on_ref);
        }
        populate_class(self, id)?;
        let proto = self.proto(id)?;
        let made = match shape.is_null().then(|| self.make_shape(id, proto)).flatten() {
            Some(shape) => {
                self.insert_wrap_cache(WrapCacheEntry {
                    ty: TypeId::of::<C>(),
                    id,
                    info,
                    shape,
                    proto: proto.raw,
                    ctor: ptr::null_mut(),
                });
                WrapperProto::Shape(shape)
            }
            None => {
                self.insert_wrap_cache(WrapCacheEntry {
                    ty: TypeId::of::<C>(),
                    id,
                    info,
                    shape: NO_SHAPE,
                    proto: proto.raw,
                    ctor: ptr::null_mut(),
                });
                WrapperProto::Value(proto)
            }
        };
        self.make_tracked_wrapper_with_info::<C>(id, info, data, kept, made, on_ref)
    }

    /// Class `id`'s entry in this realm's wrapper shapes: null until one is
    /// asked for, [`NO_SHAPE`] when there is none.
    #[inline]
    fn shape_entry(&self, id: ClassId) -> sys::spi::JSWrapperShapeRef {
        self.realm.shapes.borrow().get(id as usize).copied().unwrap_or(ptr::null_mut())
    }

    /// Makes the wrapper shape of class `id` (populated), whose prototype in
    /// this realm is `proto`, and records it, or [`NO_SHAPE`] when there is
    /// none: once per class and realm.
    #[cold]
    fn make_shape(&self, id: ClassId, proto: Value<'_>) -> Option<sys::spi::JSWrapperShapeRef> {
        let shape = self.create_shape(id, proto).unwrap_or(NO_SHAPE);
        let mut shapes = self.realm.shapes.borrow_mut();
        if shapes.len() <= id as usize {
            shapes.resize(id as usize + 1, ptr::null_mut());
        }
        shapes[id as usize] = shape;
        (shape != NO_SHAPE).then_some(shape)
    }

    /// `JSWrapperShapeCreate` for class `id` with prototype `proto` (patched
    /// JSC); `None` without it, or when JSC makes none.
    fn create_shape(&self, id: ClassId, proto: Value<'_>) -> Option<sys::spi::JSWrapperShapeRef> {
        let spi = sys::spi::get();
        let create = spi.wrapper_shape_create?;
        spi.object_make_wrapper?;
        let proto = proto.as_object()?;
        let class = self.realm.engine.classes.borrow().classes[id as usize].instance_class;
        // SAFETY: a live class and an object of this context.
        let shape = unsafe { create(self.ctx, class, proto.raw) };
        (!shape.is_null()).then_some(shape)
    }

    /// Creates a wrapper whose prototype comes from `new_target` (constructors,
    /// subclassing). Optionally registers it under `key`.
    pub fn wrap_new<C: JsClass>(
        &self,
        data: C::Data,
        new_target: Object<'_>,
        key: Option<IdentityKey>,
    ) -> JsResult<Object<'s>> {
        if let Some(cached) = self.lookup_wrap_cache(TypeId::of::<C>()) {
            if !cached.ctor.is_null() && new_target.raw == cached.ctor {
                // Once populated, `C`'s own `.prototype` is non-writable and
                // non-configurable, so `new_target.prototype` is guaranteed to
                // equal `cached.proto` with no observable JS side effects.
                let wp = if !cached.shape.is_null() && cached.shape != NO_SHAPE {
                    WrapperProto::Shape(cached.shape)
                } else {
                    // SAFETY: kept alive by the realm's protected prototype list until dispose.
                    WrapperProto::Value(unsafe { Value::from_raw(self.ctx, cached.proto) })
                };
                return self.make_wrapper_with_info::<C>(cached.id, cached.info, data, key, wp);
            }
        }
        let (id, info) = self.class_id_and_info::<C>()?;
        populate_class(self, id)?;
        let own_proto = self.proto(id)?;
        let own_ctor = self.realm.interface_object(self, 2, id)?.as_object().map_or(ptr::null_mut(), |o| o.raw);
        let shape = match self.shape_entry(id) {
            s if s.is_null() => self.make_shape(id, own_proto).unwrap_or(NO_SHAPE),
            s => s,
        };
        self.insert_wrap_cache(WrapCacheEntry {
            ty: TypeId::of::<C>(),
            id,
            info,
            shape,
            proto: own_proto.raw,
            ctor: own_ctor,
        });
        let proto = if !own_ctor.is_null() && new_target.raw == own_ctor {
            own_proto
        } else {
            self.prototype_from_constructor(new_target, C::NAME)?
        };
        let wp = if proto.raw == own_proto.raw && !shape.is_null() && shape != NO_SHAPE {
            WrapperProto::Shape(shape)
        } else {
            WrapperProto::Value(proto)
        };
        self.make_wrapper_with_info::<C>(id, info, data, key, wp)
    }

    /// Reads `new_target.prototype`, falling back per `GetPrototypeFromConstructor`
    /// to `fallback_class`'s prototype in `GetFunctionRealm(new_target)`.
    pub fn prototype_from_constructor(&self, new_target: Object<'_>, fallback_class: &str) -> JsResult<Value<'s>> {
        if let Some(p) = new_target.get_atom("prototype")?.as_object() {
            // SAFETY: `p` lives in `self.ctx`'s VM and is rooted by JS stack/caller.
            return Ok(unsafe { Value::from_raw(self.ctx, p.value().raw) });
        }
        self.fallback_prototype_for_new_target(new_target, fallback_class)
    }

    fn fallback_prototype_for_new_target(&self, new_target: Object<'_>, fallback_class: &str) -> JsResult<Value<'s>> {
        let target_realm = self.function_realm(new_target).unwrap_or_else(|| self.realm());
        let ts = target_realm.scope()?;
        let id = ts
            .realm
            .engine
            .classes
            .borrow()
            .id_of_name(fallback_class)
            .ok_or_else(|| JsError::Type(format!("class {fallback_class} is not registered").into()))?;
        populate_class(&ts, id)?;
        let raw = ts.proto(id)?.raw;
        // SAFETY: kept alive by `target_realm`'s protected prototype list.
        Ok(unsafe { Value::from_raw(self.ctx, raw) })
    }

    /// Returns the exposed constructor object for `name` in this realm.
    pub fn class_constructor_by_name(&self, name: &str) -> JsResult<Option<Value<'s>>> {
        let Some(id) = self.realm.engine.classes.borrow().id_of_name(name) else {
            return Ok(None);
        };
        Ok(Some(self.realm.interface_object(self, 2, id)?))
    }

    /// The intrinsic prototype object of class `C` in this realm (what `C.prototype` was when the
    /// realm was made; page script cannot change it).
    pub fn class_prototype<C: JsClass>(&self) -> JsResult<Value<'s>> {
        let id = self.class_id::<C>()?;
        populate_class(self, id)?;
        self.proto(id)
    }

    /// Whether [`IdentityKey::OWNED`] wrappers can be made (patched
    /// JavaScriptCore with `JSObjectMakeTrackedWrapper`).
    pub fn owned_wrappers(&self) -> bool {
        sys::spi::get().object_make_tracked_wrapper.is_some()
    }

    /// The reference of an owned wrapper of this realm (`None` for any other
    /// object).
    pub fn wrapper_ref(&self, object: Object<'_>) -> Option<WrapperRef> {
        // SAFETY: a live object of this VM.
        let h = unsafe { self.header_of_object(object.raw) }?;
        // SAFETY: the object's live payload.
        (!unsafe { (*h).object.get() }.is_null()).then_some(WrapperRef(h as usize))
    }

    /// The wrapper `r` refers to, if it is still alive.
    ///
    /// # Safety
    /// The wrapper's payload has not been dropped (see [`WrapperRef`]).
    pub unsafe fn wrapper(&self, r: WrapperRef) -> Option<Object<'s>> {
        let h = r.0 as *mut Header;
        // The collector sets the byte with the engine's thread stopped: an
        // object it has not found dead is one this thread may use, as it may
        // the object behind a weak handle.
        unsafe {
            if (*h).flags[Header::DEAD].load(std::sync::atomic::Ordering::Relaxed) != 0 {
                return None;
            }
            let o = (*h).object.get();
            (!o.is_null()).then(|| Object::from_raw(self.ctx, o))
        }
    }

    /// Forgets the wrapper of `key` in this realm: the next wrap for `key`
    /// makes a new one (an object per document on a reused Window).
    pub fn forget_identity(&self, key: IdentityKey) {
        let old = self.realm.identity.borrow_mut().remove(&key);
        if let (Some(weak), Some((_, release, _))) = (old, sys::spi::get().weak()) {
            // SAFETY: weak handles are owned by the identity map.
            unsafe { release(self.realm.engine.group(), weak) };
        }
    }

    /// Existing wrapper for `key` in this realm, if alive.
    pub fn lookup_identity(&self, key: IdentityKey) -> Option<Object<'s>> {
        let map = self.realm.identity.borrow();
        let weak = *map.get(&key)?;
        let (_, _, get) = sys::spi::get().weak()?;
        let o = unsafe { get(weak) };
        (!o.is_null()).then(|| unsafe { Object::from_raw(self.ctx, o) })
    }

    fn make_tracked_wrapper_with_info<C: JsClass>(
        &self,
        id: ClassId,
        info: *const class::ClassInfo,
        data: C::Data,
        kept: bool,
        proto: WrapperProto<'_>,
        on_ref: impl FnOnce(&C::Data, WrapperRef),
    ) -> JsResult<Object<'s>> {
        let spi = sys::spi::get();
        let make = spi.object_make_tracked_wrapper.ok_or(JsError::Unsupported(&"JSObjectMakeTrackedWrapper"))?;
        let (shape, proto) = match proto {
            WrapperProto::Shape(shape) => (shape, ptr::null()),
            WrapperProto::Value(proto) => (ptr::null_mut(), proto.raw),
        };
        let h = class::new_payload_with_info(&self.realm.engine, id, info, Kind::Instance, self.realm, None, data);
        // SAFETY: h is the payload just made, of a registered class (`info`);
        // its bytes live as long as it does, and it is freed only once JSC
        // hands it back (`class::drain_tracked`).
        let obj = unsafe {
            let class = (*(*h).info).instance_class;
            (*h).flags[Header::KEEP].store(u8::from(kept), std::sync::atomic::Ordering::Relaxed);
            let flags = (*h).flags.as_ptr() as *mut u8;
            let obj = make(self.ctx, shape, class, proto, h as *mut c_void, flags);
            if obj.is_null() && !shape.is_null() {
                match self.proto(id) {
                    Ok(proto) => make(self.ctx, ptr::null_mut(), class, proto.raw, h as *mut c_void, flags),
                    Err(_) => obj,
                }
            } else {
                obj
            }
        };
        if obj.is_null() {
            // SAFETY: no object holds the payload.
            unsafe { ((*h).drop_fn)(h) };
            return Err(JsError::Unsupported(&"JSObjectMakeTrackedWrapper"));
        }
        // SAFETY: `h` is a live `Boxed<C::Data>` just created above.
        unsafe {
            (*h).object.set(obj);
            on_ref(&(*(h as *mut class::Boxed<C::Data>)).data, WrapperRef(h as usize));
        }
        Ok(unsafe { Object::from_raw(self.ctx, obj) })
    }

    fn make_wrapper_with_info<C: JsClass>(
        &self,
        id: ClassId,
        info: *const class::ClassInfo,
        data: C::Data,
        key: Option<IdentityKey>,
        proto: WrapperProto<'_>,
    ) -> JsResult<Object<'s>> {
        let owned = key.filter(|k| k.is_owned());
        let key = key.filter(|k| !k.is_owned());
        let spi = sys::spi::get();
        if let Some(mode) = owned {
            return self.make_tracked_wrapper_with_info::<C>(
                id,
                info,
                data,
                mode == IdentityKey::OWNED_KEPT,
                proto,
                |_, _| {},
            );
        }
        let h = class::new_payload_with_info(&self.realm.engine, id, info, Kind::Instance, self.realm, key, data);
        let obj = match proto {
            WrapperProto::Shape(shape) => {
                // Object and prototype in one call (patched JSC).
                let make = spi.object_make_wrapper.expect("shapes are made with JSObjectMakeWrapper present");
                // SAFETY: a shape made in this realm.
                let obj = unsafe { make(self.ctx, shape, h as *mut c_void, ptr::null(), ptr::null_mut()) };
                if !obj.is_null() {
                    obj
                } else {
                    // JSC refused the shape: another global object made it
                    // (never so while a realm's scopes run in its context).
                    // The old way, then.
                    match self.proto(id) {
                        // SAFETY: no object holds the payload yet.
                        Ok(proto) => unsafe { self.make_object(id, h, proto.raw) },
                        Err(e) => {
                            // SAFETY: as above; dropped once.
                            unsafe { ((*h).drop_fn)(h) };
                            return Err(e);
                        }
                    }
                }
            }
            // SAFETY: no object holds the payload yet.
            WrapperProto::Value(proto) => unsafe { self.make_object(id, h, proto.raw) },
        };
        let obj = unsafe { Object::from_raw(self.ctx, obj) };
        if let Some(k) = key {
            let (create, release, _) = sys::spi::get().weak().ok_or(JsError::Unsupported(&"JSWeak"))?;
            let weak = unsafe { create(self.realm.engine.group(), obj.raw) };
            if let Some(old) = self.realm.identity.borrow_mut().insert(k, weak) {
                unsafe { release(self.realm.engine.group(), old) };
            }
        }
        Ok(obj)
    }

    /// A class `id` wrapper with payload `h` by `JSObjectMake`, then given
    /// its prototype `proto`. A new object's prototype runs no script and
    /// makes no Objective-C temporaries, so no autorelease pool is pushed
    /// (`Object::set_prototype` pushes one).
    ///
    /// # Safety
    /// `h` is a payload of class `id` that no object holds yet, and `proto`
    /// an object of this context.
    unsafe fn make_object(&self, _id: ClassId, h: *mut Header, proto: sys::JSValueRef) -> sys::JSObjectRef {
        unsafe {
            let class = (*(*h).info).instance_class;
            let obj = sys::JSObjectMake(self.ctx, class, h as *mut c_void);
            sys::JSObjectSetPrototype(self.ctx, obj, proto);
            obj
        }
    }

    /// Borrows the payload of a `C` (or subclass) wrapper. The returned guard
    /// keeps the wrapper (and so the payload) alive while it exists.
    pub fn unwrap<C: JsClass>(&self, value: Value<'_>) -> Option<Unwrapped<'s, C::Data>> {
        let (data, obj) = self.unwrap_raw::<C>(value)?;
        if !obj.is_null() {
            // SAFETY: live object; balanced by Unwrapped::drop.
            unsafe { sys::JSValueProtect(self.realm.engine.root_ctx(), obj as sys::JSValueRef) };
        }
        Some(Unwrapped { data, obj, root: self.realm.engine.root_ctx() })
    }

    /// Borrows the payload of argument `i` of a native callback. Arguments are
    /// rooted by the caller's frame for the callback's duration (JSC's
    /// argument array belongs to the calling frame, which outlives the
    /// callback), so no guard is needed.
    pub fn unwrap_arg<C: JsClass>(&self, args: &Args<'s>, i: usize) -> Option<&'s C::Data> {
        self.unwrap_raw::<C>(args.opt(i)?).map(|(d, _)| d)
    }

    /// [`Scope::unwrap`] without the guard's protect/unprotect pair, for a
    /// value something else keeps alive for `'s`: a callback's receiver or
    /// argument (rooted by the calling frame), or a value reachable from one.
    ///
    /// # Safety
    /// The wrapper must stay alive for `'s`. A value merely held in a local
    /// does not qualify: the conservative scan only sees it while the
    /// compiled code still keeps it, and a collection followed by
    /// [`crate::Engine::drain_finalized`] would free the payload.
    pub unsafe fn unwrap_rooted<C: JsClass>(&self, value: Value<'_>) -> Option<&'s C::Data> {
        self.unwrap_raw::<C>(value).map(|(d, _)| d)
    }

    /// Payload of the realm's global object, if it is (a subclass of) `C`.
    pub fn global_data<C: JsClass>(&self) -> Option<&'s C::Data> {
        let h = self.realm.global_payload.get();
        if h.is_null() {
            return None;
        }
        // SAFETY: the global payload lives as long as the realm, which this
        // scope borrows for 's.
        unsafe { class::data_of_header::<C>(h) }
    }

    /// Data and object of a `C` wrapper (object is null for the global). The
    /// brand check walks the payload's class chain (`data_of_header`): no
    /// registry borrow, no class-id lookup.
    fn unwrap_raw<C: JsClass>(&self, value: Value<'_>) -> Option<(&'s C::Data, sys::JSObjectRef)> {
        let o = value.as_object()?;
        // SAFETY: a live object of this VM; its payload lives while it does
        // (the callers root it for 's), the global's while the realm does.
        unsafe {
            let h = self.header_of_object(o.raw)?;
            let data = class::data_of_header::<C>(h)?;
            Some((data, if h == self.realm.global_payload.get() { ptr::null_mut() } else { o.raw }))
        }
    }

    /// Interface name of a native wrapper instance of this engine (not a
    /// global object), without running JavaScript. `None` for other values.
    pub fn host_class_name(&self, value: Value<'_>) -> Option<&'static str> {
        let o = value.as_object()?;
        if value.ctx != self.ctx && unsafe { sys::JSContextGetGroup(value.ctx) } != self.realm.engine.group() {
            return None;
        }
        let h = unsafe { self.header_of_object(o.raw) }?;
        if h == self.realm.global_payload.get() {
            return None;
        }
        unsafe {
            if (*h).kind != Kind::Instance {
                return None;
            }
            self.realm.engine.classes.borrow().classes.get((*h).class as usize).map(|c| c.name)
        }
    }

    /// An ordinary object whose prototype is this realm's `Object.prototype`:
    /// not callable, not an array or date, not a native wrapper. Decided
    /// natively, without invoking getters or proxy traps.
    pub fn is_plain_object(&self, value: Value<'_>) -> bool {
        let Some(o) = value.as_object() else { return false };
        if value.ctx != self.ctx && unsafe { sys::JSContextGetGroup(value.ctx) } != self.realm.engine.group() {
            return false;
        }
        if unsafe { self.header_of_object(o.raw) }.is_some() {
            return false;
        }
        let proto = self.realm.object_proto.get();
        if proto.is_null() {
            return false;
        }
        // Check prototype first: immediately rejects arrays, functions, dates,
        // and custom-prototype objects in 1 FFI call unless manually reparented.
        if unsafe { sys::JSObjectGetPrototype(self.ctx, o.raw) } != proto {
            return false;
        }
        !(o.is_function() || value.is_array() || value.is_date())
    }

    /// ECMA-262 `GetFunctionRealm`: unwraps Proxies via `get_proxy_target` and
    /// returns the target object's creation realm.
    pub fn function_realm(&self, object: Object<'_>) -> Option<Realm> {
        let mut raw = object.raw;
        if let Some(get_proxy_target) = sys::spi::get().get_proxy_target {
            for _ in 0..64 {
                // SAFETY: `raw` is a live JSObjectRef in this VM.
                let target = unsafe { get_proxy_target(raw) };
                if target.is_null() || target == raw {
                    break;
                }
                raw = target;
            }
        }
        // SAFETY: `raw` is a live JSObjectRef in `object.ctx`'s VM.
        let target = unsafe { Object::from_raw(object.ctx, raw) };
        if let Ok(helper) = self.realm.helper(self, "newTargetRealmProto") {
            if let Ok(proto) = helper.call(None, &[target.value()]) {
                if let Some(proto_obj) = proto.as_object() {
                    if let Some(realm) = self.object_realm(proto_obj) {
                        return Some(realm);
                    }
                }
            }
        }
        self.object_realm(target)
    }

    /// True when `value` is this realm's `Object.prototype` (native pointer check,
    /// no JavaScript execution).
    pub fn is_object_prototype(&self, value: Value<'_>) -> bool {
        if !value.is_object() {
            return false;
        }
        let proto = self.realm.object_proto.get();
        !proto.is_null() && value.raw == proto
    }

    /// The realm `object` was created in (the "associated realm" of a Web IDL
    /// callback), when it is a live realm of this engine: a function's own
    /// realm rather than its caller's, and a Proxy's rather than its target's.
    /// `None` without the global-context SPI, for an object of another engine
    /// or of a disposed realm. Runs no script.
    pub fn object_realm(&self, object: Object<'_>) -> Option<Realm> {
        let get_context = sys::spi::get().get_object_global_context?;
        if object.ctx != self.ctx && unsafe { sys::JSContextGetGroup(object.ctx) } != self.realm.engine.group() {
            return None;
        }
        // SAFETY: object is live in this VM; reading its global runs no script.
        let context = unsafe { get_context(object.raw) };
        if context.is_null() {
            return None;
        }
        if context == self.realm.ctx.get() {
            return Some(self.realm());
        }
        self.realm.engine.realm_for_global(context).map(|inner| Realm { inner })
    }

    /// Like [`Self::object_realm`], but returns `None` when `object` belongs to
    /// `self`'s own realm — avoiding `Rc` clone/drop and `JSContextGetGroup` on
    /// the common same-realm fast path.
    pub fn other_object_realm(&self, object: Object<'_>) -> Option<Realm> {
        let get_context = sys::spi::get().get_object_global_context?;
        let self_ctx = self.realm.ctx.get();
        if object.ctx != self_ctx && unsafe { sys::JSContextGetGroup(object.ctx) } != self.realm.engine.group() {
            return None;
        }
        // SAFETY: object is live in this VM; reading its global runs no script.
        let context = unsafe { get_context(object.raw) };
        if context.is_null() || context == self_ctx {
            return None;
        }
        self.realm.engine.realm_for_global(context).map(|inner| Realm { inner })
    }

    /// Whether `object` was created in a realm of this engine that is gone for
    /// its embedder: disposed (calls into its functions throw "Execution
    /// context was destroyed.") or lingering (its document is not fully
    /// active). A Web IDL callback from such a realm is not run. `false` when
    /// that cannot be told: without the global-context SPI, or for an object
    /// of another engine. Runs no script.
    pub fn object_realm_gone(&self, object: Object<'_>) -> bool {
        let Some(get_context) = sys::spi::get().get_object_global_context else { return false };
        if unsafe { sys::JSContextGetGroup(object.ctx) } != self.realm.engine.group() {
            return false;
        }
        // SAFETY: object is live in this VM; reading its global runs no script.
        let context = unsafe { get_context(object.raw) };
        if context.is_null() || context == self.realm.ctx.get() {
            return false;
        }
        // A disposed realm leaves the engine's map (RealmInner::dispose).
        self.realm.engine.realm_for_global(context).is_none_or(|inner| inner.ctx.get().is_null() || inner.is_lingering())
    }

    /// Tests for one of this engine's native wrappers/closures or a same-VM
    /// global object, without invoking getters, proxy traps, or other JS.
    /// Includes globals retained by another realm after their owner is disposed.
    /// This does not classify arbitrary built-in/exotic JS objects or unwrap
    /// proxies. Non-wrapper objects require the optional global-context SPI.
    pub fn is_host_object(&self, value: Value<'_>) -> JsResult<bool> {
        // A value from another still-live engine must not reach this VM's class
        // inspection API. Keeping its source context in Value makes this check
        // possible even when the original Engine owner has been dropped.
        if value.ctx != self.ctx && unsafe { sys::JSContextGetGroup(value.ctx) } != self.realm.engine.group() {
            return Err(JsError::Type("host-object inspection across engines".into()));
        }
        let Some(object) = value.as_object() else { return Ok(false) };
        let base = self.realm.engine.classes.borrow().base;
        // The registry borrow ends before entering JSC; no Rust payload is read.
        if unsafe { sys::JSValueIsObjectOfClass(self.ctx, value.raw, base) } {
            return Ok(true);
        }
        let get_context = sys::spi::get()
            .get_object_global_context
            .ok_or(JsError::Unsupported(&"object global-context inspection"))?;
        // SAFETY: object is live in this VM. Its native realm remains reachable
        // through the object, independently of the Rust Realm handle. Reading
        // the global identity does not execute script or retain another realm.
        let context = unsafe { get_context(object.raw) };
        Ok(!context.is_null() && unsafe { sys::JSContextGetGlobalObject(context) } == object.raw)
    }

    /// Payload header of an object: wrappers, or this realm's global.
    unsafe fn header_of_object(&self, obj: sys::JSObjectRef) -> Option<*mut Header> {
        unsafe {
            // Every private pointer in the VM is a wrapper header or a member
            // function payload, told apart by their first word. Reading it does
            // not take the JSC lock, unlike the class check.
            let h = sys::JSObjectGetPrivate(obj) as *mut Header;
            if !h.is_null() {
                return ((*h).tag == class::PayloadTag::Wrapper).then_some(h);
            }
            if self.is_global_object(obj) {
                let h = self.realm.global_payload.get();
                return (!h.is_null()).then_some(h);
            }
        }
        None
    }

    /// The global object's payload header (null before `set_global_data`).
    pub(crate) fn global_payload(&self) -> *mut Header {
        self.realm.global_payload.get()
    }

    /// Installs an interface on this global as a writable, configurable,
    /// non-enumerable own data property. On the fork, a custom value defers
    /// creation until the first access (including descriptor inspection).
    /// Other JSC builds materialize the same property immediately.
    pub fn define_lazy_global_interface<I: LazyGlobalInterface>(&self) -> JsResult<()> {
        let spi = sys::spi::get();
        let target = self.realm.global_target.get();
        if let (Some(install), Some(_)) = (spi.set_custom_value, spi.throw_exception) {
            if !target.is_null() {
                // SAFETY: a live global target and its interned property name.
                // The monomorphized callback needs no borrowed Rust state.
                let ok = unsafe {
                    install(self.ctx, target, crate::string::atom_raw(I::NAME), Some(read_global_interface::<I>),
                        None, sys::kJSPropertyAttributeDontEnum)
                };
                if ok { return Ok(()) }
            }
        }
        self.global().set_atom_with(I::NAME, I::value(self)?, sys::kJSPropertyAttributeDontEnum)
    }

    /// Makes `name` a constant attribute of the realm's global: a
    /// non-configurable, read-only accessor that yields `value` (a WebIDL
    /// `[LegacyUnforgeable] readonly attribute` whose value never changes for
    /// the global, a window's `document`). Reads make no callback, and the
    /// optimizing JIT compiles a global variable read of it to the constant.
    /// Replaces a configurable property of that name (a copied interface
    /// member). The realm keeps `value` until it is disposed; reads after
    /// that throw, as its callbacks do. Set once: false, and the property
    /// unchanged, when it is already non-configurable or the JavaScriptCore
    /// lacks the entry points (system framework, see
    /// [`crate::Capabilities::global_constants`]).
    pub fn define_global_constant(&self, name: &str, value: Value<'_>) -> bool {
        let spi = sys::spi::get();
        let (Some(set), Some(_), target) =
            (spi.set_constant_accessor, spi.clear_constant_accessors, self.realm.global_target.get())
        else {
            return false;
        };
        if target.is_null() {
            return false;
        }
        let n = JsString::new(name);
        // SAFETY: the live global behind this realm's proxy; `value` is a live
        // value of this engine's VM (a scope's value), kept alive by the
        // property until `dispose` clears it.
        let set = unsafe { set(self.ctx, target, n.as_raw(), value.raw, None, sys::kJSPropertyAttributeNone) };
        if set {
            self.realm.global_constants.set(true);
        }
        set
    }

    /// [`Scope::define_global_constant`] with the value made on first use:
    /// the property is the same non-configurable, read-only accessor from
    /// the start, its `get` one function for its whole life (a descriptor
    /// taken before the first read still applies after it, and after
    /// `dispose`), and the first read of it (a bare `name`, `globalThis.name`,
    /// the reified getter) calls `make` in this realm and keeps its value as
    /// the constant from then on. A realm whose script never reads it never
    /// pays for the value (a window's `document`: its wrapper installs the
    /// Document interfaces). An error from `make` is the read's, and the next
    /// read calls it again. Disposed before the first read, the realm never
    /// calls it: reads throw. False, as for `define_global_constant`, when
    /// the property exists or the JavaScriptCore lacks the entry points.
    pub fn define_lazy_global_constant(&self, name: &'static str, make: LazyGlobalConstant) -> bool {
        let spi = sys::spi::get();
        let (Some(set), Some(initializer), Some(_), target) = (
            spi.set_lazy_constant_accessor,
            spi.set_constant_accessor_initializer,
            spi.clear_constant_accessors,
            self.realm.global_target.get(),
        ) else {
            return false;
        };
        if target.is_null() {
            return false;
        }
        static INITIALIZER: std::sync::Once = std::sync::Once::new();
        // SAFETY: a function for the process's life.
        INITIALIZER.call_once(|| unsafe { initializer(Some(make_lazy_global_constant)) });
        // Listed first: nothing reads the property before it exists, and a
        // refused one is unlisted again.
        self.realm.lazy_constants.borrow_mut().push((name, make));
        let n = JsString::new(name);
        // SAFETY: the live global behind this realm's proxy.
        let set = unsafe { set(self.ctx, target, n.as_raw(), None, sys::kJSPropertyAttributeNone) };
        if set {
            self.realm.global_constants.set(true);
        } else {
            self.realm.lazy_constants.borrow_mut().pop();
        }
        set
    }

    /// Whether `obj` is the realm's global: its proxy (what script sees) or
    /// the object behind it (what a global variable's getter receives).
    pub(crate) fn is_global_object(&self, obj: sys::JSObjectRef) -> bool {
        obj == self.global_object_raw() || (!obj.is_null() && obj == self.realm.global_target.get())
    }

    /// Payload header of the global object `obj` of ANOTHER live realm of this VM (a same-origin
    /// frame's `contentWindow`, an accessible popup's window): the Window methods and attributes
    /// are not limited to the realm they were made in (WebIDL: `this` may be any object that
    /// implements Window, so `window.reportError.call(frame.contentWindow, e)` works on that
    /// frame). Only global objects resolve: a cross-origin window is a stand-in, never a global.
    /// Walks the VM's realms, so it is for the failure path of a receiver check only.
    ///
    /// # Safety
    /// `obj` must be a live object on the stack of the running callback.
    pub(crate) unsafe fn header_of_foreign_global(&self, obj: sys::JSObjectRef) -> Option<*mut Header> {
        if obj.is_null() {
            return None;
        }
        // Walks the registry in place (no allocation, no sort: a page with thousands of frames can
        // reach this through `X.prototype.m.call({})`), checking live realms first and falling back
        // to non-adopted lingering realms (e.g. a detached iframe's active-but-not-fully-active
        // Window whose realm is still held by script).
        let realms = self.realm.engine.realms.borrow();
        let match_realm = |other: &RealmInner| -> Option<*mut Header> {
            let (global, target) = (other.global_object.get(), other.global_target.get());
            if obj == global || (!target.is_null() && obj == target) {
                let h = other.global_payload.get();
                return (!h.is_null()).then_some(h);
            }
            None
        };
        for other in realms.values().filter_map(Weak::upgrade) {
            if Rc::ptr_eq(&other, self.realm) || other.ctx.get().is_null() || other.is_lingering() {
                continue;
            }
            if let Some(h) = match_realm(&other) {
                return Some(h);
            }
        }
        for other in realms.values().filter_map(Weak::upgrade) {
            if Rc::ptr_eq(&other, self.realm)
                || other.ctx.get().is_null()
                || !other.is_lingering()
                || other.global_dead()
                || other.proxy_adopted.get()
            {
                continue;
            }
            if let Some(h) = match_realm(&other) {
                return Some(h);
            }
        }
        None
    }

    /// The realm's global object (`JSContextGetGlobalObject`, cached).
    pub(crate) fn global_object_raw(&self) -> sys::JSObjectRef {
        let g = self.realm.global_object.get();
        if g.is_null() {
            unsafe { sys::JSContextGetGlobalObject(self.ctx) }
        } else {
            g
        }
    }

    /// Payload header of a callback receiver, mapping `null`/global to the
    /// realm's global object.
    ///
    /// # Safety
    /// `this` must be the receiver JSC passed to the current callback.
    pub(crate) unsafe fn header_of_receiver(&self, this: sys::JSObjectRef) -> Option<*mut Header> {
        unsafe {
            let obj = if this.is_null() { self.global_object_raw() } else { this };
            self.header_of_object(obj)
        }
    }

    /// The interface object (constructor) of `C` in this realm.
    pub fn interface<C: JsClass>(&self) -> JsResult<Object<'s>> {
        let id = self.class_id::<C>()?;
        self.realm.interface_object(self, 2, id)?.as_object().ok_or(JsError::ContextDestroyed)
    }

    /// Calls `hook(prototype, constructor)` once the members of `C` are
    /// installed in this realm, or now if they are: the embedder's additions
    /// to an interface (`@@iterator` aliases, unscopables) without installing
    /// the interface at realm creation. One hook per class; it runs where
    /// population happens, so it uses only what it captured when made.
    pub fn after_populate<C: JsClass>(&self, hook: Object<'_>) -> JsResult<()> {
        let id = self.class_id::<C>()?;
        if self.realm.populated.borrow().get(id as usize).copied().unwrap_or(false) {
            let proto = self.realm.interface_object(self, 0, id)?;
            let target = self.realm.interface_object(self, 1, id)?;
            return hook.call(None, &[proto, target]).map(|_| ());
        }
        let hooks = self.realm.helper(self, "hooks")?;
        debug_assert!(hooks.get_index(id)?.is_undefined(), "{}: one populate hook per class", C::NAME);
        hooks.set_index(id, hook.value())
    }

    /// Deletes `members` from `C`'s interface prototype object immediately if `C`
    /// is already populated in this realm, or defers deletion until `C` is populated.
    pub fn delete_prototype_members<C: JsClass>(&self, members: &'static [&'static str]) -> JsResult<()> {
        let id = self.class_id::<C>()?;
        self.delete_prototype_members_id(id, members)
    }

    /// Like [`Scope::delete_prototype_members`], looking up the class by WebIDL name.
    /// No-op if no class with `name` is registered on this engine.
    pub fn delete_prototype_members_by_name(&self, name: &str, members: &'static [&'static str]) -> JsResult<()> {
        let id = self.realm.engine.classes.borrow().id_of_name(name);
        match id {
            Some(id) => self.delete_prototype_members_id(id, members),
            None => Ok(()),
        }
    }

    fn delete_prototype_members_id(&self, id: ClassId, members: &'static [&'static str]) -> JsResult<()> {
        if self.realm.populated.borrow().get(id as usize).copied().unwrap_or(false) {
            if let Some(proto) = self.realm.interface_object(self, 0, id)?.as_object() {
                for &name in members {
                    proto.delete(name)?;
                }
            }
        } else {
            self.realm.deferred_proto_deletes.borrow_mut().push((id, members));
        }
        Ok(())
    }

    fn class_id<C: JsClass>(&self) -> JsResult<ClassId> {
        self.realm
            .engine
            .classes
            .borrow()
            .id_of::<C>()
            .ok_or_else(|| JsError::Type(format!("class {} is not registered", C::NAME).into()))
    }

    fn class_id_and_info<C: JsClass>(&self) -> JsResult<(ClassId, *const class::ClassInfo)> {
        let classes = self.realm.engine.classes.borrow();
        let id = classes
            .id_of::<C>()
            .ok_or_else(|| JsError::Type(format!("class {} is not registered", C::NAME).into()))?;
        let info = classes.classes.get(id as usize).map_or(ptr::null(), |i| &**i as *const _);
        Ok((id, info))
    }

    fn proto(&self, id: ClassId) -> JsResult<Value<'s>> {
        let protos = self.realm.protos.borrow();
        let p = protos
            .get(id as usize)
            .copied()
            .filter(|p| !p.is_null())
            .ok_or_else(|| JsError::Type("class registered after this realm was created".into()))?;
        // SAFETY: kept alive by the realm's protected prototype list.
        Ok(unsafe { Value::from_raw(self.ctx, p) })
    }

    /// Freeze a native binding's array using this realm's intrinsic.
    pub fn frozen_array(&self, items: &[Value<'_>]) -> JsResult<Value<'s>> {
        let array = self.array(items)?;
        self.realm.cached_helper(self, "freeze")?.call(None, &[array.value()])
    }

    /// True if `object` has an own property named `name` (enumerable or not),
    /// without consulting prototype chains.
    pub(crate) fn has_own_property_raw(&self, object: sys::JSObjectRef, name: sys::JSStringRef) -> Option<bool> {
        let has_own = self.realm.cached_helper(self, "hasOwn").ok()?;
        let obj = unsafe { Value::from_raw(self.ctx, object as sys::JSValueRef) };
        let key = unsafe { Value::from_raw(self.ctx, sys::JSValueMakeString(self.ctx, name)) };
        has_own.call(None, &[obj, key]).ok().map(|v| v.to_bool())
    }

    /// Stores a GC-traced hidden value on a host object (wrappers and the
    /// global only). Use for per-wrapper JS state such as event listeners so
    /// cycles through it stay collectable. Keys are constants: the thread's
    /// string for each ([`crate::atom`]) is made once.
    pub fn set_hidden(&self, object: Object<'_>, key: &'static str, value: Value<'_>) -> JsResult<()> {
        self.set_hidden_raw(object, crate::string::atom_raw(key), value)
    }

    pub fn get_hidden(&self, object: Object<'_>, key: &'static str) -> JsResult<Option<Value<'s>>> {
        self.get_hidden_raw(object, crate::string::atom_raw(key))
    }

    /// pyro: keeps `value`, of this realm, for the embedder under `name` (one per name): a root of
    /// the realm's own, like its cached helpers, so a lingering realm hands it to its global
    /// ([`Realm::linger`]) and it never keeps the realm alive by itself. A lingering realm adds
    /// no root (the value would keep its global): nothing is kept then. `name` shares a map with
    /// the cached install.js helpers: give it a space (no helper name has one).
    pub fn keep_value(&self, name: &'static str, value: Value<'_>) {
        if self.realm.is_lingering() {
            return;
        }
        self.realm.helper_cache.borrow_mut().insert(name, Persistent::new(self, value));
    }

    /// The value [`Scope::keep_value`] kept under `name`.
    pub fn kept_value(&self, name: &'static str) -> Option<Value<'s>> {
        self.realm.helper_cache.borrow().get(name).map(|p| p.get(self))
    }

    /// [`Scope::set_hidden`] for a key computed at run time (a string is
    /// made for each call).
    pub fn set_hidden_str(&self, object: Object<'_>, key: &str, value: Value<'_>) -> JsResult<()> {
        self.set_hidden_raw(object, JsString::new(key).as_raw(), value)
    }

    /// [`Scope::get_hidden`] for a key computed at run time.
    pub fn get_hidden_str(&self, object: Object<'_>, key: &str) -> JsResult<Option<Value<'s>>> {
        self.get_hidden_raw(object, JsString::new(key).as_raw())
    }

    fn set_hidden_raw(&self, object: Object<'_>, key: sys::JSStringRef, value: Value<'_>) -> JsResult<()> {
        let f = sys::spi::get().set_private_property.ok_or(JsError::Unsupported(&"JSObjectSetPrivateProperty"))?;
        let ok = unsafe { f(self.ctx, object.raw, key, value.raw) };
        if ok {
            Ok(())
        } else {
            Err(JsError::Type("hidden properties require a host object".into()))
        }
    }

    fn get_hidden_raw(&self, object: Object<'_>, key: sys::JSStringRef) -> JsResult<Option<Value<'s>>> {
        let f = sys::spi::get().get_private_property.ok_or(JsError::Unsupported(&"JSObjectGetPrivateProperty"))?;
        let v = unsafe { f(self.ctx, object.raw, key) };
        Ok((!v.is_null()).then(|| unsafe { Value::from_raw(self.ctx, v) }))
    }

    /// Like [`Scope::report_exception`], appending the module root URL to
    /// generic SyntaxError messages (e.g. linking/instantiation errors) so
    /// distinct root scripts produce distinct ErrorEvent messages.
    pub fn report_module_exception(&self, error: &JsError, _root_url: &str) {
        if matches!(error, JsError::Terminated) {
            return;
        }
        let hooks = self.realm.engine.hooks();
        let reporter = self.realm.exception_reporter.get();
        if hooks.is_none() && reporter.is_none() {
            return;
        }
        let details = error.details(self);
        if let Some(reporter) = reporter {
            if reporter(self, &details) {
                return;
            }
        }
        if let Some(h) = hooks {
            h.exception_thrown(&self.realm(), &details);
        }
    }

    /// Reports an uncaught exception: first to the realm's
    /// [`ExceptionReporter`] (a Window fires its `error` event, which may
    /// run script), then, unless that handled it, to the engine hooks
    /// (console/CDP). Termination is not an exception and is not reported.
    pub fn report_exception(&self, error: &JsError) {
        self.report_exception_with_source(error, None, None);
    }

    /// Like [`Scope::report_exception`], supplying a fallback script URL and
    /// 1-based line number for thrown non-Error values (e.g. `throw "bar"`),
    /// which carry no `sourceURL`/`line`/`column` properties of their own.
    pub fn report_exception_with_source(&self, error: &JsError, url: Option<&str>, line: Option<u32>) {
        if matches!(error, JsError::Terminated) {
            return;
        }
        let hooks = self.realm.engine.hooks();
        let reporter = self.realm.exception_reporter.get();
        if hooks.is_none() && reporter.is_none() {
            return;
        }
        let mut details = error.details(self);
        if let Some(u) = url {
            if details.url.is_none() || (u.contains('#') && details.url.as_deref() == u.split('#').next()) {
                details.url = Some(u.to_owned());
            }
        }
        if details.line.is_none() {
            if let Some(l) = line {
                details.line = Some(l.max(1));
                if details.column.is_none() {
                    details.column = Some(1);
                }
            }
        }
        if let Some(reporter) = reporter {
            if reporter(self, &details) {
                return;
            }
        }
        if let Some(h) = hooks {
            h.exception_thrown(&self.realm(), &details);
        }
    }

    /// Describes a value for remote-object protocols: `(type, subtype, className)`
    /// following CDP `Runtime.RemoteObject`.
    pub fn describe(&self, value: Value<'_>) -> JsResult<ValueDescription> {
        let packed = self.realm.cached_helper(self, "describePacked")?.call(None, &[value])?.to_string()?;
        let mut parts = packed.splitn(4, '\0');
        let mut next = || parts.next().filter(|s| !s.is_empty()).map(str::to_owned);
        Ok(ValueDescription {
            ty: next().unwrap_or_default(),
            subtype: next(),
            class_name: next(),
            description: next(),
        })
    }

    /// Own property names including non-enumerable and symbols, as an array of
    /// `{name, symbol?, value?, get?, set?, writable, enumerable, configurable, isOwn}`.
    pub fn own_properties(&self, object: Object<'_>, own_only: bool) -> JsResult<Object<'s>> {
        let r = self.realm.helper(self, "properties")?.call(None, &[object.value(), self.boolean(own_only)])?;
        r.as_object().ok_or_else(|| JsError::Type("properties helper failed".into()))
    }

    pub fn own_properties_flat(&self, object: Object<'_>, own_only: bool) -> JsResult<Object<'s>> {
        let r = self.realm.cached_helper(self, "propertiesFlat")?.call(None, &[object.value(), self.boolean(own_only)])?;
        r.as_object().ok_or_else(|| JsError::Type("propertiesFlat helper failed".into()))
    }

    /// CDP `Runtime.ObjectPreview` of an object as JSON text. `description`
    /// replaces the computed one; `promise` is a `[state, result]` array
    /// read through [`Scope::promise_probe`].
    pub fn object_preview(
        &self,
        value: Value<'_>,
        description: Option<&str>,
        promise: Option<Value<'_>>,
    ) -> JsResult<String> {
        let description = description.map_or_else(|| self.undefined(), |d| self.string(d));
        let promise = promise.unwrap_or_else(|| self.undefined());
        self.realm.cached_helper(self, "preview")?.call(None, &[value, description, promise])?.to_string()
    }

    /// CDP `internalProperties` of an object as an array of `[name, value]`
    /// pairs: `[[Prototype]]` (when asked), `[[PrimitiveValue]]` of
    /// primitive wrappers and `[[Entries]]` of a Map or Set.
    pub fn internal_properties(&self, object: Object<'_>, with_prototype: bool) -> JsResult<Object<'s>> {
        let r = self.realm.cached_helper(self, "internals")?.call(None, &[object.value(), self.boolean(with_prototype)])?;
        r.as_object().ok_or_else(|| JsError::Type("internals helper failed".into()))
    }

    /// For a promise, attaches reactions recording its settlement and
    /// returns a function reading `[state, result]`. A settled promise's
    /// reaction runs once the outermost native call into the engine returns
    /// (JavaScriptCore drains microtasks then), so read it after that.
    pub fn promise_probe(&self, value: Value<'_>) -> JsResult<Option<Object<'s>>> {
        let r = self.realm.cached_helper(self, "promiseProbe")?.call(None, &[value])?;
        Ok(r.as_object())
    }

    /// The JavaScript stack at this point, in JavaScriptCore's format (one
    /// `function@url:line:column` per line, innermost first, the helper's
    /// own frame included).
    pub fn current_stack(&self) -> JsResult<String> {
        self.realm.cached_helper(self, "stack")?.call(None, &[])?.to_string()
    }

    /// Sets a JS function's `.name` and `Function.prototype.toString` source text
    /// without binding its name into the function's own lexical scope.
    pub fn set_function_metadata(&self, func: Object<'_>, name: &str, source_text: &str) -> JsResult<()> {
        self.realm
            .cached_helper(self, "fnMeta")?
            .call(None, &[func.value(), self.string(name), self.string(source_text)])?;
        Ok(())
    }
}

/// Borrow of a wrapper payload that keeps the wrapper GC-protected.
pub struct Unwrapped<'s, T> {
    data: &'s T,
    obj: sys::JSObjectRef,
    root: sys::JSContextRef,
}

impl<T> std::ops::Deref for Unwrapped<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        self.data
    }
}

impl<T> Drop for Unwrapped<'_, T> {
    fn drop(&mut self) {
        if !self.obj.is_null() {
            // SAFETY: protected in Scope::unwrap; the engine outlives 's.
            unsafe { sys::JSValueUnprotect(self.root, self.obj as sys::JSValueRef) };
        }
    }
}

/// CDP-style classification of a value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValueDescription {
    pub ty: String,
    pub subtype: Option<String>,
    pub class_name: Option<String>,
    pub description: Option<String>,
}

/// A promise plus its resolving functions, all rooted.
pub struct Deferred {
    pub promise: Persistent,
    resolve: Persistent,
    reject: Persistent,
}

impl Deferred {
    /// The resolving function, for a host object that traces its promise
    /// capability through JavaScriptCore instead of keeping native roots.
    pub fn resolver<'s>(&self, scope: &Scope<'s>) -> Value<'s> {
        self.resolve.get(scope)
    }

    pub fn resolve(&self, scope: &Scope<'_>, value: Value<'_>) -> JsResult<()> {
        let f = self.resolve.get(scope).as_object().expect("resolve");
        crate::engine::timed_settle(scope.ctx, false, || f.call(None, &[value]).map(|_| ()))
    }
    pub fn reject(&self, scope: &Scope<'_>, value: Value<'_>) -> JsResult<()> {
        let f = self.reject.get(scope).as_object().expect("reject");
        crate::engine::timed_settle(scope.ctx, true, || f.call(None, &[value]).map(|_| ()))
    }
}

/// An interface constructor cached by its realm's bindings, for
/// [`Scope::define_lazy_global_interface`].
pub trait LazyGlobalInterface {
    const NAME: &'static str;
    fn value<'s>(s: &Scope<'s>) -> JsResult<Value<'s>>;
}

unsafe fn read_global_interface_impl<I: LazyGlobalInterface>(ctx: sys::JSContextRef) -> sys::JSValueRef {
    let mut exc = ptr::null();
    // SAFETY: JSC calls a CustomValue with its slot base's realm as ctx,
    // including when another realm reads the descriptor.
    unsafe {
        let spi = sys::spi::get();
        let value = class::guard(ctx, &mut exc, ptr::null(), |s| I::value(s).map(|v| v.raw));
        if !exc.is_null() {
            spi.throw_exception.expect("checked at installation")(ctx, exc);
        }
        if value.is_null() { sys::JSValueMakeUndefined(ctx) } else { value }
    }
}

#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
unsafe extern "sysv64" fn read_global_interface<I: LazyGlobalInterface>(
    ctx: sys::JSContextRef, _holder: sys::JSValueRef, _uid: *const c_void,
) -> sys::JSValueRef {
    unsafe { read_global_interface_impl::<I>(ctx) }
}

#[cfg(not(all(target_os = "windows", target_arch = "x86_64")))]
unsafe extern "C" fn read_global_interface<I: LazyGlobalInterface>(
    ctx: sys::JSContextRef, _holder: sys::JSValueRef, _uid: *const c_void,
) -> sys::JSValueRef {
    unsafe { read_global_interface_impl::<I>(ctx) }
}

/// What makes the value of a lazy global constant
/// ([`Scope::define_lazy_global_constant`]), in the realm it belongs to.
pub type LazyGlobalConstant = Rc<dyn for<'a> Fn(&Scope<'a>) -> JsResult<Value<'a>>>;

/// The process's initializer of lazy constant accessors
/// (`JSSetConstantAccessorInitializer`): the first read of one in `ctx`'s
/// realm. JavaScriptCore keeps the value as the constant.
unsafe extern "C" fn make_lazy_global_constant(
    ctx: sys::JSContextRef,
    object: sys::JSObjectRef,
    name: sys::JSStringRef,
    exc: *mut sys::JSValueRef,
) -> sys::JSValueRef {
    unsafe {
        class::guard(ctx, exc, ptr::null(), |scope| {
            // SAFETY: the property's name, alive during the call.
            let name = JsString::from_raw_borrowed(name);
            // Cloned out: `make` may define or read other lazy constants.
            let make = {
                let table = scope.realm.lazy_constants.borrow();
                table.iter().find(|(n, _)| name.eq_str(n)).map(|(_, m)| m.clone())
            };
            // Only this realm's global holds its lazy constants.
            match make {
                Some(make) if scope.is_global_object(object) => Ok(make(scope)?.raw),
                _ => Err(JsError::ContextDestroyed),
            }
        })
    }
}

pub(crate) unsafe extern "C" fn closure_call(
    ctx: sys::JSContextRef,
    function: sys::JSObjectRef,
    this: sys::JSObjectRef,
    argc: usize,
    argv: *const sys::JSValueRef,
    exc: *mut sys::JSValueRef,
) -> sys::JSValueRef {
    unsafe {
        // Read `function`'s payload header once for both candidate realm and dispatch.
        let h = if !function.is_null() {
            let h = sys::JSObjectGetPrivate(function) as *mut Header;
            if !h.is_null() && (*h).tag == class::PayloadTag::Wrapper { h } else { ptr::null_mut() }
        } else {
            ptr::null_mut()
        };
        let candidate = (!h.is_null()).then(|| &(*h).realm_ref);
        class::guard_in(ctx, candidate, exc, ptr::null(), |scope| {
            if h.is_null() || (*h).kind != Kind::Closure || (*h).info.is_null() {
                return Err(JsError::illegal_invocation());
            }
            // SAFETY: stored by `class::new_closure_payload` as a `ClosureCallFn`.
            let call: class::ClosureCallFn = std::mem::transmute((*h).info);
            let this_v = if this.is_null() { scope.undefined() } else { Value::from_raw(ctx, this as sys::JSValueRef) };
            let args = Args::from_raw(ctx, argc, argv);
            call(scope, h, this_v, args)
        })
    }
}

// ---------------------------------------------------------------------------
// Realm creation

const HELPERS_JS: &str = include_str!("helpers.js");
const HELPERS_COLD_JS: &str = include_str!("helpers_cold.js");

fn is_cold_helper(name: &str) -> bool {
    matches!(
        name,
        "describe"
            | "describePacked"
            | "properties"
            | "propertiesFlat"
            | "preview"
            | "internals"
            | "promiseProbe"
            | "windowProxy"
            | "crossOriginWindow"
    )
}

pub(crate) fn create(engine: &Rc<EngineInner>, options: RealmOptions) -> JsResult<Realm> {
    let realm = allocate(engine, options)?;
    make_context(&realm)?;
    Ok(realm)
}

/// A realm with its id, name and origin, whose context, interfaces and
/// `setup` are made by its first [`Realm::scope`].
pub(crate) fn create_deferred(engine: &Rc<EngineInner>, options: RealmOptions, setup: DeferredSetup) -> JsResult<Realm> {
    let realm = allocate(engine, options)?;
    *realm.inner.deferred.borrow_mut() = Some(setup);
    Ok(realm)
}

/// The realm's state without a context: its id is taken now.
fn allocate(engine: &Rc<EngineInner>, options: RealmOptions) -> JsResult<Realm> {
    if engine.is_shut_down() {
        return Err(JsError::ContextDestroyed);
    }
    if let Some(id) = options.global_class {
        if id as usize >= engine.classes.borrow().classes.len() {
            return Err(JsError::Type("unknown global class".into()));
        }
    }
    let id = RealmId(engine.next_realm_id.get());
    engine.next_realm_id.set(id.0 + 1);
    let inner = Rc::new(RealmInner {
        id,
        name: options.name,
        origin: RefCell::new(options.origin),
        engine: engine.clone(),
        ctx: Cell::new(ptr::null_mut()),
        deferred: RefCell::new(None),
        core: Rc::new(RealmCore::new()),
        protos: RefCell::new(Vec::new()),
        shapes: RefCell::new(Vec::new()),
        wrap_cache: std::cell::UnsafeCell::new([WrapCacheEntry::EMPTY; WRAP_CACHE_SIZE]),
        wrap_cache_next: Cell::new(0),
        interfaces: RefCell::new(None),
        compile_hooks: RefCell::new(None),
        populated: RefCell::new(Vec::new()),
        interface_created: RefCell::new(Vec::new()),
        defining_exposed: Cell::new(None),
        immutable_chain_ids: RefCell::new(Vec::new()),
        deferred_proto_deletes: RefCell::new(Vec::new()),
        identity: RefCell::new(rustc_hash::FxHashMap::default()),
        shared_strings: RefCell::new(rustc_hash::FxHashMap::default()),
        interned: RefCell::new(crate::interned::InternedStrings::new()),
        member_fns: RefCell::new(Vec::new()),
        helpers: RefCell::new(None),
        cold_helpers_loaded: Cell::new(false),
        helper_cache: RefCell::new(rustc_hash::FxHashMap::default()),
        object_proto: Cell::new(ptr::null()),
        function_proto: Cell::new(ptr::null()),
        dom_exception: Cell::new(ptr::null_mut()),
        error_ctors: Cell::new([ptr::null_mut(); 4]),
        then_helper: Cell::new(ptr::null_mut()),
        fn_cache: RefCell::new(rustc_hash::FxHashMap::default()),
        module_loader: Cell::new(ptr::null_mut()),
        module_fetcher: RefCell::new(None),
        native_callback_hook: RefCell::new(None),
        has_native_callback_hook: Cell::new(false),
        has_popup_proxies: Cell::new(false),
        has_cross_origin_windows: Cell::new(false),
        unhandled_rejection_handler: Cell::new(None),
        rejections: RefCell::new(Default::default()),
        exception_reporter: Cell::new(None),
        native_callback_pending: RefCell::new(None),
        native_callback_hook_active: Cell::new(false),
        inline_modules: RefCell::new(HashMap::new()),
        inline_module_bases: RefCell::new(HashMap::new()),
        resolved_modules: RefCell::new(Vec::new()),
        has_import_map: Cell::new(false),
        embedder: RefCell::new(None),
        current_event: Cell::new(ptr::null()),
        named_properties: RefCell::new(None),
        global_class: options.global_class,
        global_payload: Cell::new(ptr::null_mut()),
        global_object: Cell::new(ptr::null_mut()),
        global_target: Cell::new(ptr::null_mut()),
        proxy_adopted: Cell::new(false),
        is_shield: Cell::new(false),
        global_constants: Cell::new(false),
        lazy_constants: RefCell::new(Vec::new()),
        global_members_on_instance: Cell::new(false),
        console_counts: RefCell::new(Default::default()),
        console_timers: RefCell::new(Default::default()),
        linger: Cell::new(ptr::null_mut()),
    });
    Ok(Realm { inner })
}

/// Makes the context of an allocated realm and installs the interfaces,
/// console and module loader; `EngineHooks::realm_created` fires.
fn make_context(realm: &Realm) -> JsResult<()> {
    let inner = &realm.inner;
    let engine = &inner.engine;
    // Not once the owner was dropped either, as `Engine::create_realm_in_current_thread`
    // refuses then: a deferred realm first entered after that is not made.
    if !engine.is_live() {
        return Err(JsError::ContextDestroyed);
    }
    // Always the default global implementation (JSAPIGlobalObject): only it
    // supports the module loader. Its [[Prototype]] is immutable, so a host
    // global class is emulated by copying its members onto the global
    // (WebIDL puts [Global] interface members on the instance anyway).
    let ctx = unsafe { sys::JSGlobalContextCreateInGroup(engine.group(), ptr::null()) };
    // A window's chain gets a named properties object, as in the standard: own
    // members and `var`s are found (and cached) first, and only a name the global
    // lacks reaches it. The public API cannot change the global's prototype.
    if inner.global_class.is_some() {
        if let Some(install) = sys::spi::get().install_named_properties {
            // SAFETY: fresh context; nothing holds its global proxy yet.
            unsafe { install(ctx, crate::class::named_properties_filter, Some(crate::class::named_properties_get)) };
        }
    }
    inner.ctx.set(ctx);
    // SAFETY: fresh, retained global context.
    inner.global_object.set(unsafe { sys::JSContextGetGlobalObject(ctx) });
    if let Some(target) = sys::spi::get().get_proxy_target {
        // SAFETY: the cached global proxy of a live context.
        let t = unsafe { target(inner.global_object.get()) };
        inner.global_target.set(t as sys::JSObjectRef);
    }
    engine.realms.borrow_mut().insert(ctx as usize, Rc::downgrade(inner));
    engine.note_realm_addresses([ctx as usize, inner.global_object.get() as usize, inner.global_target.get() as usize]);
    // SAFETY: an alias of `inner` that is never dropped (no count of its
    // own); `RealmCore::live` hands it out only until `dispose`.
    let alias = std::mem::ManuallyDrop::new(unsafe { Rc::from_raw(Rc::as_ptr(inner)) });
    let _ = inner.core.realm.set(alias);
    inner.core.ctx.set(ctx as sys::JSContextRef);
    if let Some(history) = engine.coverage_realms.borrow_mut().as_mut() {
        history.insert(ctx as usize, inner.id);
    }
    {
        let _watchdog = crate::engine::WatchdogPause::new(engine);
        let scope = realm.scope()?;
        let helpers = scope.eval_static(HELPERS_JS, "lightpanda://internal/helpers.js")?;
        *realm.inner.helpers.borrow_mut() = Some(Persistent::new(&scope, helpers));
        // Read intrinsic references kept alive by `helpers._intrinsics` (0 extra Persistent roots).
        let intr = helpers
            .as_object()
            .expect("helpers")
            .get_atom("_intrinsics")?
            .as_object()
            .expect("_intrinsics");
        let dom_exc = intr.get_index(0)?.as_object().expect("DOMException").raw;
        let function_proto = intr.get_index(1)?.raw;
        let object_proto = intr.get_index(2)?;
        let error_ctors = [
            intr.get_index(3)?.as_object().expect("TypeError").raw,
            intr.get_index(4)?.as_object().expect("RangeError").raw,
            intr.get_index(5)?.as_object().expect("SyntaxError").raw,
            intr.get_index(6)?.as_object().expect("ReferenceError").raw,
        ];
        let then_helper = intr.get_index(7)?.as_object().expect("then").raw;
        realm.inner.dom_exception.set(dom_exc);
        realm.inner.function_proto.set(function_proto);
        realm.inner.object_proto.set(object_proto.raw);
        realm.inner.error_ctors.set(error_ctors);
        realm.inner.then_helper.set(then_helper);
        install_classes(&scope, object_proto)?;
        install_console(&scope)?;
        install_rejection_tracking(&scope)?;
        if engine.caps.modules {
            let h = unsafe {
                sys::modules::pyro_jsc_module_loader_install(ctx, module_fetch, module_base_url, ptr::null_mut())
            };
            realm.inner.module_loader.set(h);
        }
    }
    if let Some(h) = engine.hooks() {
        h.realm_created(realm);
    }
    Ok(())
}

/// Creates every interface object of the realm, with their inheritance.
/// Interface prototype objects and the prototype/static members are made on
/// first use of the class (`populate_class`): a wrap of it or a subclass, or
/// any property operation on its interface object (a Proxy over the
/// constructor whose traps populate and then forward). Interface objects stay
/// data properties of the global, so descriptors and identities match eager
/// installation. The global class chain is populated here (its members are
/// copied onto the global).
fn install_classes(scope: &Scope<'_>, object_proto: Value<'_>) -> JsResult<()> {
    let realm = scope.realm;
    let reg = realm.engine.classes.borrow();
    let global = scope.global();
    let populate = make_native_fn(scope, "populate", populate_tramp);
    let keys = MemberKeys::new(Some(realm));
    let n = reg.classes.len();
    let global_chain = realm.global_class.map(|gid| {
        let mut chain = vec![gid];
        while let Some(p) = reg.classes[*chain.last().expect("non-empty") as usize].parent {
            chain.push(p);
        }
        chain.reverse();
        chain
    });
    let spi = sys::spi::get();
    let target = realm.global_target.get();
    let use_lazy = spi.set_custom_value.is_some()
        && spi.throw_exception.is_some()
        && !target.is_null()
        && n <= crate::accessors::CLASS_SLOTS;
    let immutable_chain_ids: Vec<ClassId> =
        if spi.set_global_proxy_refuses_prevent_extensions.is_some() && spi.set_named_properties_chain.is_some() {
            global_chain.iter().flatten().copied().collect()
        } else {
            Vec::new()
        };
    *realm.immutable_chain_ids.borrow_mut() = immutable_chain_ids.clone();
    let result = if use_lazy {
        let init = realm.helper(scope, "initLazyInterfaces")?;
        let custom_value = spi.set_custom_value.expect("checked in use_lazy");
        for (i, info) in reg.classes.iter().enumerate() {
            if info.def.exposed {
                let ok = unsafe {
                    custom_value(
                        scope.ctx,
                        target,
                        crate::string::atom_raw(info.name),
                        Some(crate::accessors::CLASS_GETTERS[i]),
                        None,
                        sys::kJSPropertyAttributeDontEnum,
                    )
                };
                debug_assert!(ok, "JSObjectSetCustomValue failed for {}", info.name);
            }
        }
        *realm.interface_created.borrow_mut() = vec![false; n];
        init.call(None, &[object_proto, populate.value()])?
    } else {
        let install = realm.helper(scope, "installInterfaces")?;
        // One call into JavaScript for all classes: per-class calls cost a VM
        // entry each, which dominated realm creation. The class table is the
        // registry's, kept as it registers classes: one string of names and
        // one Int32Array (`ClassRegistry::spec_names`).
        let (spec_names, spec_data) = reg.spec();
        let names = scope.string(spec_names);
        let data = scope.int32_array(spec_data)?;
        // Filled in one JSObjectMakeArray call: the Vec on this stack keeps
        // each new function alive without per-element JSObjectSetPropertyAtIndex.
        let mut natives_raw = Vec::with_capacity(n);
        for info in reg.classes.iter() {
            let native = match info.def.constructor {
                Some(c) => {
                    make_member_fn(scope.ctx, &realm.engine, reg.member, c, None, info.name, info.def.ctor_length, &keys)?
                        .raw as sys::JSValueRef
                }
                None => scope.null().raw,
            };
            natives_raw.push(native);
        }
        let natives = raw_array(scope, &natives_raw)?;
        let immutable_ids: Vec<i32> = immutable_chain_ids.iter().map(|&id| id as i32).collect();
        let immutable_chain = scope.int32_array(&immutable_ids)?.value();
        *realm.interface_created.borrow_mut() = vec![true; n];
        install.call(
            None,
            &[names, data.value(), natives.value(), object_proto, global.value(), populate.value(), immutable_chain],
        )?
    };
    let result = result.as_object().expect("installInterfaces result");
    let lists: Vec<Object<'_>> = (0..3)
        .map(|k| result.get_index(k).map(|v| v.as_object().expect("installInterfaces list")))
        .collect::<JsResult<_>>()?;
    // Prototype objects come with population (`materialize`).
    let protos = vec![ptr::null(); n];
    let interfaces = [0, 1, 2].map(|k| Persistent::new(scope, lists[k].value()));
    // [LegacyFactoryFunction]s of exposed classes: global constructors over
    // the class's prototype (`Image`), lazily populated like the interface.
    let factories: Vec<(ClassId, &'static str, u32, class::MemberCall)> = reg
        .classes
        .iter()
        .enumerate()
        .filter(|(_, info)| info.def.exposed)
        .flat_map(|(i, info)| info.def.legacy_factories.iter().map(move |f| (i as ClassId, f.name, f.length, f.call)))
        .collect();
    if !factories.is_empty() {
        let legacy_factories = realm.helper(scope, "legacyFactories")?;
        let mut args = Vec::with_capacity(2 + factories.len() * 4);
        args.push(global.value());
        args.push(populate.value());
        for (id, name, length, call) in factories {
            let native = make_member_fn(scope.ctx, &realm.engine, reg.member, call, None, name, length, &keys)?;
            let js_name = unsafe { Value::from_raw(scope.ctx, sys::JSValueMakeString(scope.ctx, crate::string::atom_raw(name))) };
            args.push(js_name);
            args.push(native.value());
            args.push(scope.number(length as f64));
            args.push(scope.number(id as f64));
        }
        legacy_factories.call(None, &args)?;
    }
    let global_name = realm.global_class.map(|gid| reg.classes[gid as usize].name);
    let global_accessors: Vec<_> = global_chain
        .iter()
        .flatten()
        .flat_map(|id| reg.classes[*id as usize].def.global_accessors.iter().copied())
        .collect();
    let member_class = reg.member;
    let immutable_proto_class = reg.immutable_proto;
    // The pure getters of the global's classes, root-first (see below).
    let global_pure: Vec<(ClassId, &'static str, u16, bool)> = global_chain
        .iter()
        .flatten()
        .flat_map(|c| reg.classes[*c as usize].def.accessors.iter().map(move |a| (*c, a)))
        .filter_map(|(c, a)| Some((c, a.name, a.slot.filter(|_| a.pure)?, a.set.is_some())))
        .collect();
    // The lazily made interface objects (`global_value_accessor`) of the global's classes, with their
    // slots (see the installation after `installGlobal`).
    let global_values: Vec<(ClassId, &'static str, u16)> = global_chain
        .iter()
        .flatten()
        .flat_map(|c| reg.classes[*c as usize].def.accessors.iter().map(move |a| (*c, a)))
        .filter_map(|(c, a)| Some((c, a.name, a.slot.filter(|_| a.value)?)))
        .collect();
    drop(reg);
    *realm.protos.borrow_mut() = protos;
    *realm.interfaces.borrow_mut() = Some(interfaces);
    *realm.populated.borrow_mut() = vec![false; n];
    if let (Some(chain), Some(name)) = (global_chain, global_name) {
        let gid = *chain.last().expect("non-empty");
        let target = realm.global_target.get();
        // WebIDL puts a [Global] interface's members on the global itself.
        // They are defined there directly (custom accessors on the object
        // behind the proxy), and the interface prototype object stays empty
        // until a script reaches the interface, whose population then copies
        // them (`copy_global_members`). Populating the prototype and copying
        // every member from it cost each realm two definitions per member.
        // Without the proxy's target, the members are copied from the
        // populated prototype as before.
        // WebIDL (interface prototype object): the prototype objects of a [Global] interface and of
        // every interface it inherits from are immutable prototype exotic objects
        // (Object.setPrototypeOf(EventTarget.prototype, {}) throws in a window). Patch 0043 gives
        // that to objects of a class: these are made as such, ahead of `materialize`, which then
        // uses them. Without the patch they stay ordinary objects.
        // (Patch 0041 too: it builds the window's chain without setting these prototypes'.)
        let spi = sys::spi::get();
        if spi.set_global_proxy_refuses_prevent_extensions.is_some() && spi.set_named_properties_chain.is_some() {
            let helpers = realm.helpers.borrow().as_ref().ok_or(JsError::ContextDestroyed)?.get(scope);
            let class_protos =
                helpers.as_object().expect("helpers").get("classProtos")?.as_object().expect("classProtos array");
            let mut parent = object_proto;
            for &c in &chain {
                // SAFETY: a live immortal class; the realm's live context and an object of it.
                let raw = unsafe { sys::JSObjectMake(scope.ctx, immutable_proto_class, ptr::null_mut()) };
                unsafe { sys::JSObjectSetPrototype(scope.ctx, raw, parent.raw) };
                let proto = unsafe { Value::from_raw(scope.ctx, raw as sys::JSValueRef) };
                class_protos.set_index(c, proto)?;
                parent = proto;
            }
        }
        let on_instance = !target.is_null();
        if on_instance {
            if let Some(&parent) = chain.iter().rev().nth(1) {
                populate_class(scope, parent)?;
            }
            materialize(scope, gid)?;
        } else {
            populate_class(scope, gid)?;
        }
        // Patch 0041: the window inherits from Window.prototype, which inherits from the named
        // properties object, which inherits from EventTarget.prototype, as in WebIDL. Without it
        // the chain stays global -> named properties object -> Object.prototype, and
        // `installGlobal` emulates the rest.
        if chain.len() >= 2 {
            if let Some(set) = sys::spi::get().set_named_properties_chain {
                let interface = realm.interface_object(scope, 0, gid)?.as_object();
                let parent = realm.interface_object(scope, 0, chain[chain.len() - 2])?.as_object();
                if let (Some(interface), Some(parent)) = (interface, parent) {
                    // SAFETY: the realm's live context and two of its prototype objects.
                    unsafe { set(realm.global_ctx()?, interface.raw, parent.raw) };
                    // Non-Window [Global] interfaces (workers) have no named properties object:
                    // link `<Worker>GlobalScope.prototype` directly to `WorkerGlobalScope.prototype`.
                    if name != "Window" {
                        unsafe { sys::JSObjectSetPrototype(scope.ctx, interface.raw, parent.raw) };
                    }
                }
            }
        }
        // Patch 0043: a window's global proxy is a WindowProxy, whose [[PreventExtensions]] fails.
        if name == "Window" {
            if let Some(set) = sys::spi::get().set_global_proxy_refuses_prevent_extensions {
                // SAFETY: the realm's live context.
                unsafe { set(realm.global_ctx()?) };
            }
        }
        // Chain root-first: copy members onto the global, brand instanceof.
        let install_global = realm.helper(scope, "installGlobal")?;
        let mut ps = crate::RootedVec::new();
        let mut cs = crate::RootedVec::new();
        let mut ts = crate::RootedVec::new();
        for c in &chain {
            ps.push(scope, realm.interface_object(scope, 0, *c)?);
            cs.push(scope, realm.interface_object(scope, 2, *c)?);
            ts.push(scope, realm.interface_object(scope, 1, *c)?);
        }
        let ps = rooted_array(scope, &ps)?;
        let cs = rooted_array(scope, &cs)?;
        let ts = rooted_array(scope, &ts)?;
        install_global.call(
            None,
            &[global.value(), ps.value(), cs.value(), ts.value(), scope.string(name), scope.boolean(on_instance)],
        )?;
        // `installGlobal` copied each attribute as an accessor of functions,
        // which a global variable read (`document`) calls through a host
        // call frame. A pure getter is a custom accessor of the global
        // instead, as on its prototype, so an inline cache calls it directly
        // and its dispatch takes the lean path for the global's payload.
        if let (Some(install), false) = (sys::spi::get().set_custom_accessor, target.is_null()) {
            for (_, name, slot, has_set) in global_pure.into_iter().filter(|e| !on_instance || e.0 != gid) {
                let n = crate::string::atom_raw(name);
                let setter = has_set.then(|| crate::accessors::SETTERS[usize::from(slot)]);
                let getter = Some(crate::accessors::GETTERS[usize::from(slot)]);
                // SAFETY: the live global behind this realm's proxy; the copy
                // is configurable.
                unsafe {
                    let mut exc = ptr::null();
                    sys::JSObjectDeleteProperty(scope.ctx, target, n, &mut exc);
                    install(scope.ctx, target, n, getter, setter, sys::kJSPropertyAttributeNone);
                }
            }
        }
        // WebIDL: an interface object is a data property of the global. `install_members_raw` makes
        // the global's own class's lazy interface objects that way (a custom value, patch 0034), but
        // `installGlobal` copied those of its parent classes as accessors of functions: a worker
        // global's class (DedicatedWorkerGlobalScope) holds almost none, its parent
        // WorkerGlobalScope all of them, so `Object.getOwnPropertyDescriptor(self,
        // "ReadableStreamDefaultReader").get` existed in workers. They are installed on the global's
        // object as custom values over the copies; the leaf class's own are done below, after.
        if let (Some(install), false) = (sys::spi::get().set_custom_value, target.is_null()) {
            for (_, name, slot) in global_values.iter().filter(|e| e.0 != gid) {
                let n = crate::string::atom_raw(name);
                let getter = Some(crate::accessors::GETTERS[usize::from(*slot)]);
                // SAFETY: the live global behind this realm's proxy; the copy is configurable.
                unsafe {
                    let mut exc = ptr::null();
                    sys::JSObjectDeleteProperty(scope.ctx, target, n, &mut exc);
                    install(scope.ctx, target, n, getter, None, sys::kJSPropertyAttributeDontEnum);
                }
            }
        }
        if on_instance {
            // After the parents' copies: a member of the same name replaces
            // one, as its copy did.
            let helpers = realm.helpers.borrow().as_ref().ok_or(JsError::ContextDestroyed)?.get(scope);
            let helpers = helpers.as_object().ok_or(JsError::ContextDestroyed)?;
            let interface = realm.interface_object(scope, 1, gid)?.as_object().ok_or(JsError::ContextDestroyed)?;
            let part = MemberPart::Instance(target);
            install_members_raw(scope.ctx, &realm.engine, Some(realm), gid, global, interface, helpers, part)?;
            realm.global_members_on_instance.set(true);
        }
        if !global_accessors.is_empty() {
            let custom = sys::spi::get().set_custom_accessor;
            let mut remaining = Vec::new();
            for spec in global_accessors {
                if let (Some(install), false, Some(slot)) = (custom, target.is_null(), spec.slot) {
                    let n = crate::string::atom_raw(spec.name);
                    let getter = Some(crate::accessors::GETTERS[usize::from(slot)]);
                    let setter = spec.set.map(|_| crate::accessors::SETTERS[usize::from(slot)]);
                    let attrs = if spec.configurable {
                        sys::kJSPropertyAttributeNone
                    } else {
                        sys::kJSPropertyAttributeDontDelete
                    };
                    // SAFETY: the live global behind this realm's proxy.
                    if unsafe { install(scope.ctx, target, n, getter, setter, attrs) } {
                        continue;
                    }
                }
                remaining.push(spec);
            }
            if !remaining.is_empty() {
                // One helper call defines all remaining accessors.
                let accessors = realm.helper(scope, "accessors")?;
                let function_proto = scope.function_prototype()?;
                let len = remaining.len();
                let (mut names_raw, mut getters_raw, mut setters_raw, mut configs_raw) = (
                    Vec::with_capacity(len),
                    Vec::with_capacity(len),
                    Vec::with_capacity(len),
                    Vec::with_capacity(len),
                );
                for spec in remaining {
                    let getter = make_member_fn(scope.ctx, &realm.engine, member_class, spec.get, None, spec.name, 0, &keys)?;
                    if let Some(proto) = function_proto {
                        unsafe { sys::JSObjectSetPrototype(scope.ctx, getter.raw, proto.raw) };
                    }
                    let setter = if let Some(call) = spec.set {
                        let setter = make_member_fn(scope.ctx, &realm.engine, member_class, call, None, spec.name, 1, &keys)?;
                        if let Some(proto) = function_proto {
                            unsafe { sys::JSObjectSetPrototype(scope.ctx, setter.raw, proto.raw) };
                        }
                        setter.raw as sys::JSValueRef
                    } else {
                        scope.undefined().raw
                    };
                    let js_name = unsafe { sys::JSValueMakeString(scope.ctx, crate::string::atom_raw(spec.name)) };
                    names_raw.push(js_name);
                    getters_raw.push(getter.raw as sys::JSValueRef);
                    setters_raw.push(setter);
                    configs_raw.push(scope.boolean(spec.configurable).raw);
                }
                let (names, getters, setters, configs) = (
                    raw_array(scope, &names_raw)?,
                    raw_array(scope, &getters_raw)?,
                    raw_array(scope, &setters_raw)?,
                    raw_array(scope, &configs_raw)?,
                );
                accessors.call(
                    None,
                    &[global.value(), names.value(), getters.value(), setters.value(), configs.value()],
                )?;
            }
        }
    }
    // Eagerly populate core DOM interfaces that were installed directly without
    // a lazy `Proxy` wrapper (`SPEC_EAGER`) when not using lazy custom values.
    if !use_lazy {
        let eager_ids = realm.engine.classes.borrow().eager_ids.clone();
        for id in eager_ids {
            populate_class(scope, id)?;
        }
    }
    Ok(())
}

/// Ensures the JS constructor / interface object (and its parent chain) exists
/// in `realm.interfaces` for `id`.
pub(crate) fn ensure_interface_created<'s>(scope: &Scope<'s>, id: ClassId) -> JsResult<Value<'s>> {
    let realm = scope.realm;
    let chain = {
        let reg = realm.engine.classes.borrow();
        let created = realm.interface_created.borrow();
        if created.get(id as usize).copied().unwrap_or(true) {
            return realm.interface_object(scope, 2, id);
        }
        let mut chain = Vec::new();
        let mut c = Some(id);
        while let Some(cur) = c {
            if created.get(cur as usize).copied().unwrap_or(true) {
                break;
            }
            chain.push(cur);
            c = reg.classes[cur as usize].parent;
        }
        chain.reverse();
        chain
    };
    let keys = MemberKeys::new(Some(realm));
    let ensure = realm.cached_helper(scope, "ensureInterface")?;
    for c in chain {
        let (name, parent, ctor_length, flags, ctor, member_class, eager) = {
            let reg = realm.engine.classes.borrow();
            let info = reg.classes.get(c as usize).ok_or(JsError::Type("unknown class".into()))?;
            let d = &info.def;
            let eager = crate::class::is_eager_dom_interface(info.name);
            let flags = reg.spec().1[c as usize * crate::class::SPEC_STRIDE + 2];
            (
                info.name,
                info.parent.map_or(-1, |p| p as i32),
                d.ctor_length,
                flags,
                d.constructor,
                reg.member,
                eager,
            )
        };
        let native = match ctor {
            Some(f) => make_member_fn(scope.ctx, &realm.engine, member_class, f, None, name, ctor_length, &keys)?.value(),
            None => scope.null(),
        };
        let is_immutable = realm.immutable_chain_ids.borrow().contains(&c);
        let js_name =
            unsafe { Value::from_raw(scope.ctx, sys::JSValueMakeString(scope.ctx, crate::string::atom_raw(name))) };
        ensure.call(
            None,
            &[
                scope.number(f64::from(c)),
                js_name,
                scope.number(f64::from(parent)),
                scope.number(f64::from(ctor_length)),
                scope.number(f64::from(flags)),
                native,
                scope.boolean(is_immutable),
            ],
        )?;
        realm.interface_created.borrow_mut()[c as usize] = true;
        if eager {
            populate_class(scope, c)?;
        }
    }
    realm.interface_object(scope, 2, id)
}

/// Materializes a lazy exposed WebIDL interface property on `globalThis` upon first
/// read (or `Object.getOwnPropertyDescriptor`) and replaces the custom value with a
/// plain configurable, writable, non-enumerable data property.
pub(crate) fn read_exposed_class_interface(scope: &Scope<'_>, id: ClassId) -> JsResult<sys::JSValueRef> {
    let realm = scope.realm;
    if realm.defining_exposed.get() == Some(id) {
        return Ok(realm.interface_object(scope, 2, id)?.raw);
    }
    let ctor = ensure_interface_created(scope, id)?;
    let name = {
        let reg = realm.engine.classes.borrow();
        reg.classes.get(id as usize).ok_or(JsError::Type("unknown class".into()))?.name
    };
    struct DefiningGuard<'a>(&'a RealmInner, Option<ClassId>);
    impl Drop for DefiningGuard<'_> {
        fn drop(&mut self) {
            self.0.defining_exposed.set(self.1);
        }
    }
    let prev = realm.defining_exposed.replace(Some(id));
    let _guard = DefiningGuard(realm, prev);
    let js_name = unsafe { Value::from_raw(scope.ctx, sys::JSValueMakeString(scope.ctx, crate::string::atom_raw(name))) };
    realm
        .cached_helper(scope, "defineExposed")?
        .call(None, &[scope.global().value(), js_name, ctor])?;
    Ok(ctor.raw)
}

fn raw_array<'s>(scope: &Scope<'s>, items: &[sys::JSValueRef]) -> JsResult<Object<'s>> {
    let mut exc = ptr::null();
    // SAFETY: `items` are live values of `scope.ctx` rooted on the caller's stack/Vec.
    let o = unsafe { sys::JSObjectMakeArray(scope.ctx, items.len(), items.as_ptr(), &mut exc) };
    check(scope.ctx, exc)?;
    Ok(unsafe { Object::from_raw(scope.ctx, o) })
}

fn rooted_array<'s>(scope: &Scope<'s>, items: &crate::RootedVec) -> JsResult<Object<'s>> {
    let mut exc = ptr::null();
    let o = items.with_raw(|raw| unsafe { sys::JSObjectMakeArray(scope.ctx, raw.len(), raw.as_ptr(), &mut exc) });
    check(scope.ctx, exc)?;
    Ok(unsafe { Object::from_raw(scope.ctx, o) })
}

/// `populate(id)` for the interface proxies. Installing into a disposed realm
/// is impossible: throw the same error as every other use of it.
unsafe extern "C" fn populate_tramp(
    ctx: sys::JSContextRef,
    _function: sys::JSObjectRef,
    _this: sys::JSObjectRef,
    argc: usize,
    argv: *const sys::JSValueRef,
    exc: *mut sys::JSValueRef,
) -> sys::JSValueRef {
    let undefined = unsafe { sys::JSValueMakeUndefined(ctx) };
    if realm_for_ctx(ctx).is_none() {
        // Disposed realm: install from the state its helper object keeps.
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _depth = class::DepthGuard::enter();
            let args = unsafe { Args::from_raw(ctx, argc, argv) };
            let id = args.get(0).to_number()? as ClassId;
            let h = args.get(1).as_object().ok_or(JsError::ContextDestroyed)?;
            populate_disposed(ctx, id, h)
        }));
        return match outcome {
            Ok(Ok(())) => undefined,
            Ok(Err(JsError::Thrown(p))) => {
                if !exc.is_null() {
                    unsafe { *exc = p.as_raw() };
                }
                ptr::null()
            }
            Ok(Err(e)) => {
                unsafe { crate::error::throw_message(ctx, &e.to_string(), exc) };
                ptr::null()
            }
            Err(_) => {
                unsafe { crate::error::throw_message(ctx, "Internal error: panic in populate", exc) };
                ptr::null()
            }
        };
    }
    unsafe {
        class::guard(ctx, exc, ptr::null(), |s| {
            let id = Args::from_raw(ctx, argc, argv).get(0).to_number()?;
            populate_class(s, id as ClassId)?;
            Ok(undefined)
        })
    }
}

/// Installs the prototype/static members of `id` and its ancestors in this
/// realm, once. No RefCell borrow is held across calls into JavaScript.
pub(crate) fn populate_class(scope: &Scope<'_>, id: ClassId) -> JsResult<()> {
    let realm = scope.realm;
    // Root-first chain of classes still to populate.
    let chain = {
        let reg = realm.engine.classes.borrow();
        let populated = realm.populated.borrow();
        if populated.get(id as usize).copied().unwrap_or(true) {
            return Ok(()); // done, or unknown/disposed (callers report those)
        }
        let mut chain = Vec::new();
        let mut c = Some(id);
        while let Some(cur) = c {
            if populated.get(cur as usize).copied().unwrap_or(true) {
                break;
            }
            chain.push(cur);
            c = reg.classes[cur as usize].parent;
        }
        chain.reverse();
        chain
    };
    for c in chain {
        // Marked first: member installation does not re-enter population
        // (it defines on the prototype and the proxy target directly).
        realm.populated.borrow_mut()[c as usize] = true;
        let done = materialize(scope, c)
            .and_then(|()| match realm.global_class == Some(c) && realm.global_members_on_instance.get() {
                true => copy_global_members(scope, c),
                false => install_members(scope, c, MemberPart::All),
            })
            .and_then(|()| mirror_populated(scope, c));
        if let Err(e) = done {
            realm.populated.borrow_mut()[c as usize] = false;
            return Err(e);
        }
        if !realm.deferred_proto_deletes.borrow().is_empty() {
            let mut pending: Vec<&'static [&'static str]> = Vec::new();
            realm.deferred_proto_deletes.borrow_mut().retain(|&(cid, members)| {
                if cid == c {
                    pending.push(members);
                    false
                } else {
                    true
                }
            });
            if !pending.is_empty() {
                if let Some(proto) = realm.interface_object(scope, 0, c)?.as_object() {
                    for members in pending {
                        for &name in members {
                            proto.delete(name)?;
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

/// Makes the interface prototype object of `id` (helpers.js `materialize`)
/// unless it exists: once per class and realm, when the class is first
/// populated, so a realm makes only the prototypes its page reaches.
fn materialize(scope: &Scope<'_>, id: ClassId) -> JsResult<()> {
    let realm = scope.realm;
    if realm.protos.borrow().get(id as usize).is_some_and(|p| !p.is_null()) {
        return Ok(());
    }
    ensure_interface_created(scope, id)?;
    let proto = realm.cached_helper(scope, "materialize")?.call(None, &[scope.number(f64::from(id))])?;
    // Kept alive by the protected prototype list, where `materialize` put it.
    if let Some(slot) = realm.protos.borrow_mut().get_mut(id as usize) {
        *slot = proto.raw;
    }
    Ok(())
}

/// Mirrors the populated flag into the helper object, which is what
/// population after disposal consults (`populate_disposed`).
fn mirror_populated(scope: &Scope<'_>, id: ClassId) -> JsResult<()> {
    let helpers = scope.realm.helpers.borrow().as_ref().ok_or(JsError::ContextDestroyed)?.get(scope);
    let flags = helpers.as_object().expect("helpers").get_atom("populated")?.as_object().expect("populated array");
    flags.set_index(id, scope.boolean(true))
}

/// The global class's own members, already on the global (see
/// `install_classes`): defined on its interface prototype object as the
/// global has them (the same functions), then the interface's other steps.
fn copy_global_members(scope: &Scope<'_>, id: ClassId) -> JsResult<()> {
    let realm = scope.realm;
    let (global_own_only, names) = {
        let reg = realm.engine.classes.borrow();
        let d = &reg.classes.get(id as usize).ok_or(JsError::Type("unknown class".into()))?.def;
        // Lazily made interface objects stay on the global alone (WebIDL: not prototype members);
        // copying one would read it, which makes it.
        let names: Vec<&'static str> = if d.global_own_only {
            Vec::new()
        } else {
            d.methods.iter().map(|m| m.name).chain(d.accessors.iter().filter(|a| !a.value).map(|a| a.name)).collect()
        };
        (d.global_own_only, names)
    };
    if !global_own_only {
        let mut names_raw = Vec::with_capacity(names.len());
        for n in &names {
            names_raw.push(unsafe { sys::JSValueMakeString(scope.ctx, crate::string::atom_raw(n)) });
        }
        let names_array = raw_array(scope, &names_raw)?;
        let proto = realm.interface_object(scope, 0, id)?;
        realm.helper(scope, "copyMembers")?.call(None, &[scope.global().value(), proto, names_array.value()])?;
    }
    install_members(scope, id, MemberPart::Interface)
}

fn install_members(scope: &Scope<'_>, id: ClassId, part: MemberPart) -> JsResult<()> {
    let realm = scope.realm;
    let proto = realm.interface_object(scope, 0, id)?;
    let target = realm.interface_object(scope, 1, id)?;
    let helpers = realm.helpers.borrow().as_ref().ok_or(JsError::ContextDestroyed)?.get(scope);
    let (Some(proto), Some(target), Some(helpers)) = (proto.as_object(), target.as_object(), helpers.as_object())
    else {
        return Err(JsError::Type("invalid interface state".into()));
    };
    install_members_raw(scope.ctx, &realm.engine, Some(realm), id, proto, target, helpers, part)
}

/// Which members of a class one installation defines.
#[derive(Clone, Copy, PartialEq, Eq)]
enum MemberPart {
    All,
    /// Methods and attributes only, onto the global (`proto` is its proxy);
    /// custom accessors go on the object behind the proxy, given here.
    Instance(sys::JSObjectRef),
    /// Everything but those: constants, statics, iteration, hooks.
    Interface,
}

/// Installs `id`'s members onto `proto`/`target` using only `ctx` and the
/// realm's helper object, so it also works for a disposed realm (whose
/// interface objects are still referenced from another realm).
/// A callable object for a member: `member_call` reads the boxed
/// `MemberCall` from its private data; `member_finalize` frees it. `length`
/// and `name` are defined like a built-in function's (non-writable,
/// non-enumerable, configurable), in that order.
fn make_member_fn(
    ctx: sys::JSContextRef,
    engine: &EngineInner,
    class: sys::JSClassRef,
    call: class::MemberCall,
    pure: Option<class::MethodHFn>,
    name: &'static str,
    length: u32,
    keys: &MemberKeys,
) -> JsResult<Object<'static>> {
    // The patched JSC makes an internal function that call inline caches link
    // to directly; a C API callback object is called through JSC's host-call
    // slow path every time. The payload has no finalizer there: its realm
    // keeps it, then the engine until the realm's global is dead.
    if let Some(make) = sys::spi::get().make_function_with_data {
        // A disposed realm would never clear it again (see `member_fns`).
        let realm = keys.realm.filter(|r| !r.ctx.get().is_null());
        let cell = Cell::new(realm.map(Rc::downgrade));
        let mut payload = Box::new(class::MemberPayload { tag: class::PayloadTag::Member, call, pure, realm: cell });
        let data = &mut *payload as *mut class::MemberPayload as *mut c_void;
        // The realm owns it: the function is made in its context, so its
        // global is the realm's. A disposed realm's goes to the engine.
        match realm {
            Some(r) => {
                debug_assert_eq!(r.ctx.get() as usize, ctx as usize, "member functions are made in their realm");
                r.member_fns.borrow_mut().push(payload)
            }
            None => engine.member_payloads.borrow_mut().push(payload),
        }
        let n = crate::string::atom_raw(name);
        let f = unsafe { make(ctx, n, length, Some(class::member_call_data), data) };
        if f.is_null() {
            return Err(JsError::Type("cannot create function".into()));
        }
        return Ok(unsafe { Object::from_raw(ctx, f) });
    }
    // No realm: this payload is freed by `member_finalize` (see `MemberPayload::realm`).
    let payload = class::MemberPayload { tag: class::PayloadTag::Member, call, pure, realm: Cell::new(None) };
    let payload = Box::into_raw(Box::new(payload)) as *mut c_void;
    let f = unsafe { Object::from_raw(ctx, sys::JSObjectMake(ctx, class, payload)) };
    let attrs = sys::kJSPropertyAttributeReadOnly | sys::kJSPropertyAttributeDontEnum;
    unsafe {
        let mut exc = ptr::null();
        let len = sys::JSValueMakeNumber(ctx, length as f64);
        sys::JSObjectSetProperty(ctx, f.raw, keys.length.as_raw(), len, attrs, &mut exc);
        check(ctx, exc)?;
        let nm = sys::JSValueMakeString(ctx, crate::string::atom_raw(name));
        sys::JSObjectSetProperty(ctx, f.raw, keys.name.as_raw(), nm, attrs, &mut exc);
        check(ctx, exc)?;
    }
    Ok(f)
}

/// What every member function of one installation pass shares: the
/// `length` and `name` keys, and the realm the functions belong to (`None`
/// for a disposed realm).
struct MemberKeys<'a> {
    length: JsString,
    name: JsString,
    realm: Option<&'a Rc<RealmInner>>,
}

impl<'a> MemberKeys<'a> {
    fn new(realm: Option<&'a Rc<RealmInner>>) -> MemberKeys<'a> {
        MemberKeys { length: crate::atom("length"), name: crate::atom("name"), realm }
    }
}

#[allow(clippy::too_many_arguments)]
fn install_members_raw(
    ctx: sys::JSContextRef,
    engine: &EngineInner,
    realm: Option<&Rc<RealmInner>>,
    id: ClassId,
    proto: Object<'_>,
    target: Object<'_>,
    helpers: Object<'_>,
    part: MemberPart,
) -> JsResult<()> {
    // Copied out so no registry borrow spans calls into JavaScript.
    let (methods, accessors, constants, statics, iterable, on_global, jit_getters) = {
        let reg = engine.classes.borrow();
        let d = &reg.classes.get(id as usize).ok_or(JsError::Type("unknown class".into()))?.def;
        // Members of the global's class chain run on the global, which is not
        // a wrapper: JSC's own check of a DOM attribute's receiver refuses it.
        let mut on_global = false;
        let mut class = realm.and_then(|r| r.global_class);
        while let Some(c) = class {
            if c == id {
                on_global = true;
                break;
            }
            class = reg.classes[c as usize].parent;
        }
        (
            d.methods.iter().map(|m| (m.name, m.length, m.call, m.pure)).collect::<Vec<_>>(),
            d.accessors
                .iter()
                .map(|a| (a.name, a.get, a.set, a.slot, a.enumerable, a.configurable, a.value))
                .collect::<Vec<_>>(),
            d.constants.clone(),
            d.statics.iter().map(|m| (m.name, m.length, m.call)).collect::<Vec<_>>(),
            if d.indexed_iterable {
                Some("iterable")
            } else if d.indexed_iterator {
                Some("iterator")
            } else {
                None
            },
            on_global,
            d.jit_getters,
        )
    };
    // SAFETY (all raw constructors below): ctx is the live callback/scope context.
    let num = |n: f64| unsafe { Value::from_raw(ctx, sys::JSValueMakeNumber(ctx, n)) };
    let string = |t: &'static str| unsafe { Value::from_raw(ctx, sys::JSValueMakeString(ctx, crate::string::atom_raw(t))) };
    let undefined = unsafe { Value::from_raw(ctx, sys::JSValueMakeUndefined(ctx)) };
    let helper = |name: &'static str| -> JsResult<Object<'_>> {
        helpers.get_atom(name)?.as_object().ok_or_else(|| JsError::Type("missing helper".into()))
    };
    // A live realm's own Function.prototype; a disposed one's global's.
    let cached = realm.map(|r| r.function_proto.get()).filter(|p| !p.is_null());
    let function_proto = match cached {
        // SAFETY: protected by the realm until its disposal.
        Some(p) => Some(unsafe { Value::from_raw(ctx, p) }),
        None => unsafe {
            let global = Object::from_raw(ctx, sys::JSContextGetGlobalObject(ctx));
            global.get_atom("Function")?.as_object().map(|f| f.get_atom("prototype")).transpose()?
        },
    };
    let member_class = engine.classes.borrow().member;
    let keys = MemberKeys::new(realm);
    let has_make_fn_with_data = sys::spi::get().make_function_with_data.is_some();
    let native_pure = |name: &'static str, length: u32, call: class::MemberCall, pure: Option<class::MethodHFn>| -> JsResult<Object<'_>> {
        let f = make_member_fn(ctx, engine, member_class, call, pure, name, length, &keys)?;
        // `make_function_with_data` creates a JSC `InternalFunction` that already
        // inherits `%Function.prototype%`; only C API callback objects need `SetPrototype`.
        if !has_make_fn_with_data {
            if let Some(p) = function_proto {
                unsafe { sys::JSObjectSetPrototype(ctx, f.raw, p.raw) };
            }
        }
        Ok(f)
    };
    let native = |name: &'static str, length: u32, call: class::MemberCall| native_pure(name, length, call, None);
    let members = helper("members")?;
    // Where custom accessors go: for the global's own members, the object
    // behind its proxy.
    let own_holder = matches!(part, MemberPart::Instance(_));
    let (holder, instance, interface) = match part {
        MemberPart::All => (proto.raw, true, true),
        MemberPart::Instance(holder) => (holder, true, false),
        MemberPart::Interface => (proto.raw, false, true),
    };
    let methods = if instance { methods } else { Vec::new() };
    let accessors = if instance { accessors } else { Vec::new() };
    let mut batch = MemberBatch::new(ctx, &members, &[proto.raw]);
    for (name, length, call, pure) in methods {
        batch.push(name, native_pure(name, length, call, pure)?.raw as sys::JSValueRef)?;
    }
    batch.flush()?;
    let custom = sys::spi::get().set_custom_accessor;
    let mut acc_names = [ptr::null(); MEMBER_BATCH];
    let mut acc_gets = [ptr::null(); MEMBER_BATCH];
    let mut acc_sets = [ptr::null(); MEMBER_BATCH];
    let mut acc_configs = [ptr::null(); MEMBER_BATCH];
    let mut acc_enums = [ptr::null(); MEMBER_BATCH];
    let mut acc_len = 0usize;
    let mut acc_helper: Option<Object<'_>> = None;
    let mut flush_accessors = |len: &mut usize,
                               names: &[sys::JSValueRef; MEMBER_BATCH],
                               gets: &[sys::JSValueRef; MEMBER_BATCH],
                               sets: &[sys::JSValueRef; MEMBER_BATCH],
                               configs: &[sys::JSValueRef; MEMBER_BATCH],
                               enums: &[sys::JSValueRef; MEMBER_BATCH]|
     -> JsResult<()> {
        let n = *len;
        if n == 0 {
            return Ok(());
        }
        let accessors_helper = match &acc_helper {
            Some(h) => *h,
            None => *acc_helper.insert(helper("accessors")?),
        };
        let make_arr = |items: &[sys::JSValueRef]| -> JsResult<Value<'_>> {
            let mut exc = ptr::null();
            let o = unsafe { sys::JSObjectMakeArray(ctx, items.len(), items.as_ptr(), &mut exc) };
            check(ctx, exc)?;
            if o.is_null() {
                return Err(JsError::Type("cannot create array".into()));
            }
            Ok(unsafe { Value::from_raw(ctx, o as sys::JSValueRef) })
        };
        let names_v = make_arr(&names[..n])?;
        let gets_v = make_arr(&gets[..n])?;
        let sets_v = make_arr(&sets[..n])?;
        let configs_v = make_arr(&configs[..n])?;
        let enums_v = make_arr(&enums[..n])?;
        accessors_helper.call(None, &[proto.value(), names_v, gets_v, sets_v, configs_v, enums_v])?;
        *len = 0;
        Ok(())
    };
    for (name, get, set, slot, enumerable, configurable, value) in accessors {
        let mut attributes = if enumerable { sys::kJSPropertyAttributeNone } else { sys::kJSPropertyAttributeDontEnum };
        if !configurable {
            attributes |= sys::kJSPropertyAttributeDontDelete;
        }
        if let (Some(install), Some(slot)) = (custom, slot) {
            // A custom accessor: inline caches call the getter directly
            // (`crate::accessors`); enumerable and configurable like the
            // ordinary form below.
            // The thread's string for the static name: no string made and
            // released per member and realm.
            let n = crate::string::atom_raw(name);
            let setter = set.map(|_| crate::accessors::SETTERS[usize::from(slot)]);
            let getter = Some(crate::accessors::GETTERS[usize::from(slot)]);
            // A pure getter is a DOM attribute to the JITs, which then call
            // it with the receiver proven a wrapper (`fast_getter_dispatch`).
            // A global's pure getter keeps the custom accessor, whose
            // dispatch takes the lean path for the global's payload, as does
            // one of a class that asked for that
            // (`ClassDef::attributes_without_jit_getters`).
            // Only where the property lives on the global itself (the object behind the window's
            // proxy): a custom value on a prototype is called with the prototype.
            let as_value = sys::spi::get().set_custom_value.filter(|_| value && own_holder);
            let ok = match (as_value, crate::accessors::fast_entry(slot), sys::spi::get().set_fast_getter) {
                // A lazily made interface object: a custom value, which reads as a data property.
                // No setter: an assignment (or the getter's own replacement) makes it a plain value.
                (Some(set_value), _, _) => unsafe { set_value(ctx, holder, n, getter, None, attributes) },
                (None, Some((entry, context, result)), Some(fast)) if !on_global && jit_getters => unsafe {
                    fast(ctx, holder, n, getter, setter, attributes, Some(entry), context, result, true)
                },
                _ => unsafe { install(ctx, holder, n, getter, setter, attributes) },
            };
            if ok {
                continue;
            }
        }
        if acc_len == MEMBER_BATCH {
            flush_accessors(&mut acc_len, &acc_names, &acc_gets, &acc_sets, &acc_configs, &acc_enums)?;
        }
        let g = native(name, 0, get)?;
        let st = match set {
            // Web IDL attribute setters have one argument on both installation paths.
            Some(f) => native(name, 1, f)?.raw as sys::JSValueRef,
            None => undefined.raw,
        };
        acc_names[acc_len] = string(name).raw;
        acc_gets[acc_len] = g.raw as sys::JSValueRef;
        acc_sets[acc_len] = st;
        acc_configs[acc_len] = unsafe { sys::JSValueMakeBoolean(ctx, configurable) };
        acc_enums[acc_len] = unsafe { sys::JSValueMakeBoolean(ctx, enumerable) };
        acc_len += 1;
    }
    flush_accessors(&mut acc_len, &acc_names, &acc_gets, &acc_sets, &acc_configs, &acc_enums)?;
    if !interface {
        return Ok(());
    }
    // Each on the interface object, then on the prototype; one call into
    // JavaScript per batch instead of two per constant.
    let constant_list = helper("constants")?;
    let mut batch = MemberBatch::new(ctx, &constant_list, &[target.raw, proto.raw]);
    for (name, v) in constants {
        batch.push(name, num(v).raw)?;
    }
    batch.flush()?;
    let mut batch = MemberBatch::new(ctx, &members, &[target.raw]);
    for (name, length, call) in statics {
        batch.push(name, native(name, length, call)?.raw as sys::JSValueRef)?;
    }
    batch.flush()?;
    if let Some(kind) = iterable {
        helper(kind)?.call(None, &[proto.value()])?;
    }
    // The embedder's own steps for this interface (`Scope::after_populate`).
    if let Some(hook) = helper("hooks")?.get_index(id)?.as_object() {
        hook.call(None, &[proto.value(), target.value()])?;
    }
    Ok(())
}

/// Named values of one population step, for the helper `members(target,
/// name, function, ...)` (methods, statics) or `constants(target, proto,
/// name, value, ...)`: defined, not assigned (see there), in one call into
/// JavaScript per batch instead of one per value. The arguments wait in an
/// array on this stack, which JavaScriptCore scans conservatively: it keeps
/// each new function alive until the helper has defined it, without a
/// protection per member.
struct MemberBatch<'h> {
    ctx: sys::JSContextRef,
    helper: &'h Object<'h>,
    /// The helper's leading objects, then `name, value` pairs: `len` set.
    args: [sys::JSValueRef; 2 + 2 * MEMBER_BATCH],
    lead: usize,
    len: usize,
}

/// Values per call of a batch helper (most classes have fewer).
const MEMBER_BATCH: usize = 32;

impl<'h> MemberBatch<'h> {
    fn new(ctx: sys::JSContextRef, helper: &'h Object<'h>, lead: &[sys::JSObjectRef]) -> MemberBatch<'h> {
        let mut args = [ptr::null(); 2 + 2 * MEMBER_BATCH];
        for (slot, o) in args.iter_mut().zip(lead) {
            *slot = *o as sys::JSValueRef;
        }
        MemberBatch { ctx, helper, args, lead: lead.len(), len: lead.len() }
    }

    fn push(&mut self, name: &'static str, value: sys::JSValueRef) -> JsResult<()> {
        if self.len + 2 > self.args.len() {
            self.flush()?;
        }
        self.args[self.len + 1] = value;
        // SAFETY: the live callback/scope context; the thread's string for
        // the static name (`atom_raw`) outlives the call.
        self.args[self.len] = unsafe { sys::JSValueMakeString(self.ctx, crate::string::atom_raw(name)) };
        self.len += 2;
        Ok(())
    }

    fn flush(&mut self) -> JsResult<()> {
        if self.len == self.lead {
            return Ok(());
        }
        let _pool = crate::autorelease::Pool::new();
        let mut exc = ptr::null();
        // SAFETY: `args[..len]` are live values of `ctx` (see the type).
        unsafe {
            sys::JSObjectCallAsFunction(
                self.ctx,
                self.helper.raw,
                ptr::null_mut(),
                self.len,
                self.args.as_ptr(),
                &mut exc,
            )
        };
        self.len = self.lead;
        check(self.ctx, exc)
    }
}

/// Population of a disposed realm's interface (reachable from another realm):
/// its state lives in the helper object `h` (`classProtos`, `classTargets`,
/// `populated`, the last recorded at disposal), so the result is the same API
/// eager installation exposed; calling native members then throws as before.
fn populate_disposed(ctx: sys::JSContextRef, id: ClassId, h: Object<'_>) -> JsResult<()> {
    let engine = crate::engine::engine_for_ctx(ctx).ok_or(JsError::ContextDestroyed)?;
    let targets = h.get("classTargets")?.as_object().ok_or(JsError::ContextDestroyed)?;
    let populated = h.get("populated")?.as_object().ok_or(JsError::ContextDestroyed)?;
    let chain = {
        let reg = engine.classes.borrow();
        let mut chain = Vec::new();
        let mut c = Some(id);
        while let Some(cur) = c {
            if cur as usize >= reg.classes.len() || populated.get_index(cur)?.to_bool() {
                break;
            }
            chain.push(cur);
            c = reg.classes[cur as usize].parent;
        }
        chain.reverse();
        chain
    };
    let yes = unsafe { Value::from_raw(ctx, sys::JSValueMakeBoolean(ctx, true)) };
    let no = unsafe { Value::from_raw(ctx, sys::JSValueMakeBoolean(ctx, false)) };
    let make = h.get("materialize")?.as_object().ok_or(JsError::ContextDestroyed)?;
    for c in chain {
        // A prototype nothing reached before the realm closed is made now,
        // and one whose making failed part way completed (`materialize`
        // repeats its steps): `classProtos` alone does not say it is whole.
        // SAFETY: a number in the live callback context.
        let id = unsafe { Value::from_raw(ctx, sys::JSValueMakeNumber(ctx, f64::from(c))) };
        let proto = make.call(None, &[id])?.as_object();
        let (Some(proto), Some(target)) = (proto, targets.get_index(c)?.as_object()) else {
            return Err(JsError::ContextDestroyed);
        };
        populated.set_index(c, yes)?;
        if let Err(e) = install_members_raw(ctx, &engine, None, c, proto, target, h, MemberPart::All) {
            populated.set_index(c, no)?;
            return Err(e);
        }
    }
    Ok(())
}

fn make_native_fn<'s>(scope: &Scope<'s>, name: &'static str, call: sys::JSObjectCallAsFunctionCallbackRaw) -> Object<'s> {
    let n = crate::string::atom_raw(name);
    unsafe { Object::from_raw(scope.ctx, sys::JSObjectMakeFunctionWithCallback(scope.ctx, n, Some(call))) }
}

/// What a console method does beyond forwarding its arguments.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ConsoleMethod {
    /// Forwards its arguments at this level.
    Plain(ConsoleLevel),
    Count,
    CountReset,
    Time,
    TimeLog,
    TimeEnd,
    /// `timeStamp`, `profile` and `profileEnd`: Chrome hands these to its
    /// tracing and profiler agents and sends no `Runtime.consoleAPICalled`;
    /// with neither here they do nothing.
    Ignored,
}

macro_rules! console_methods {
    ($($name:literal => $method:expr),* $(,)?) => {
        fn install_console(scope: &Scope<'_>) -> JsResult<()> {
            let tls = crate::engine::callback_tls();
            let _pool = crate::autorelease::Pool::new_with(tls);
            let console = scope.object();
            $(
                {
                    unsafe extern "C" fn tramp(
                        ctx: sys::JSContextRef,
                        _f: sys::JSObjectRef,
                        _this: sys::JSObjectRef,
                        argc: usize,
                        argv: *const sys::JSValueRef,
                        exc: *mut sys::JSValueRef,
                    ) -> sys::JSValueRef {
                        unsafe { console_call(ctx, $method, argc, argv, exc) }
                    }
                    let n = crate::string::atom_raw_with(tls, $name);
                    let mut exc = ptr::null();
                    unsafe {
                        let f = sys::JSObjectMakeFunctionWithCallback(scope.ctx, n, Some(tramp));
                        sys::JSObjectSetProperty(
                            scope.ctx,
                            console.raw,
                            n,
                            f as sys::JSValueRef,
                            sys::kJSPropertyAttributeNone,
                            &mut exc,
                        );
                    }
                    crate::value::check_with(tls, scope.ctx, exc)?;
                }
            )*
            // WebIDL "namespace object" (https://webidl.spec.whatwg.org/#namespace-object): its
            // [[Prototype]] is a fresh ordinary object with no properties of its own (so not
            // `Object.prototype` itself), and `@@toStringTag` is "console" (not writable, not
            // enumerable, configurable).
            scope.realm.helper(scope, "initConsole")?.call(None, &[console.value()])?;
            let attrs = sys::kJSPropertyAttributeDontEnum;
            scope.global().set_atom_with("console", console.value(), attrs)
        }
    };
}

console_methods! {
    "log" => ConsoleMethod::Plain(ConsoleLevel::Log),
    "debug" => ConsoleMethod::Plain(ConsoleLevel::Debug),
    "info" => ConsoleMethod::Plain(ConsoleLevel::Info),
    "warn" => ConsoleMethod::Plain(ConsoleLevel::Warning),
    "error" => ConsoleMethod::Plain(ConsoleLevel::Error),
    "dir" => ConsoleMethod::Plain(ConsoleLevel::Dir),
    "dirxml" => ConsoleMethod::Plain(ConsoleLevel::Dirxml),
    "table" => ConsoleMethod::Plain(ConsoleLevel::Table),
    "trace" => ConsoleMethod::Plain(ConsoleLevel::Trace),
    "assert" => ConsoleMethod::Plain(ConsoleLevel::Assert),
    "clear" => ConsoleMethod::Plain(ConsoleLevel::Clear),
    "count" => ConsoleMethod::Count,
    "countReset" => ConsoleMethod::CountReset,
    "group" => ConsoleMethod::Plain(ConsoleLevel::StartGroup),
    "groupCollapsed" => ConsoleMethod::Plain(ConsoleLevel::StartGroupCollapsed),
    "groupEnd" => ConsoleMethod::Plain(ConsoleLevel::EndGroup),
    "time" => ConsoleMethod::Time,
    "timeLog" => ConsoleMethod::TimeLog,
    "timeEnd" => ConsoleMethod::TimeEnd,
    "timeStamp" => ConsoleMethod::Ignored,
    "profile" => ConsoleMethod::Ignored,
    "profileEnd" => ConsoleMethod::Ignored,
}

/// Milliseconds since `start` as Chrome prints them (`0.0625`).
fn console_elapsed(start: std::time::Instant) -> String {
    let ms = start.elapsed().as_nanos() as f64 / 1e6;
    format!("{ms}")
}

/// The message and level of a counting or timing call (console.spec.whatwg.org
/// "count", "time" ...; texts as Chrome's), `None` when it reports nothing.
fn console_label_call(realm: &RealmInner, method: ConsoleMethod, label: String) -> Option<(ConsoleLevel, String)> {
    Some(match method {
        ConsoleMethod::Count => {
            let mut counts = realm.console_counts.borrow_mut();
            let n = counts.entry(label.clone()).or_insert(0);
            *n += 1;
            (ConsoleLevel::Count, format!("{label}: {n}"))
        }
        ConsoleMethod::CountReset => match realm.console_counts.borrow_mut().get_mut(&label) {
            Some(n) => {
                *n = 0;
                return None;
            }
            None => (ConsoleLevel::Warning, format!("Count for '{label}' does not exist")),
        },
        ConsoleMethod::Time => {
            let mut timers = realm.console_timers.borrow_mut();
            if timers.contains_key(&label) {
                (ConsoleLevel::Warning, format!("Timer '{label}' already exists"))
            } else {
                timers.insert(label, std::time::Instant::now());
                return None;
            }
        }
        // Chrome reports timeLog as a plain log.
        ConsoleMethod::TimeLog => match realm.console_timers.borrow().get(&label) {
            Some(&start) => (ConsoleLevel::Log, format!("{label}: {} ms", console_elapsed(start))),
            None => (ConsoleLevel::Warning, format!("Timer '{label}' does not exist")),
        },
        ConsoleMethod::TimeEnd => match realm.console_timers.borrow_mut().remove(&label) {
            Some(start) => (ConsoleLevel::TimeEnd, format!("{label}: {} ms", console_elapsed(start))),
            None => (ConsoleLevel::Warning, format!("Timer '{label}' does not exist")),
        },
        ConsoleMethod::Plain(_) | ConsoleMethod::Ignored => return None,
    })
}

/// Hands a console call to the embedder. A panicking hook is the
/// embedder's bug, not the page's: it is not thrown into the script (the
/// call's own errors, a label's ToString, are).
fn console_notify(hooks: &dyn crate::engine::EngineHooks, realm: &Realm, level: ConsoleLevel, values: &[Value<'_>]) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| hooks.console_api(realm, level, values)));
}

unsafe fn console_call(
    ctx: sys::JSContextRef,
    method: ConsoleMethod,
    argc: usize,
    argv: *const sys::JSValueRef,
    exc: *mut sys::JSValueRef,
) -> sys::JSValueRef {
    let undefined = unsafe { sys::JSValueMakeUndefined(ctx) };
    unsafe {
        // Errors (a label's ToString) are thrown to the caller.
        class::guard(ctx, exc, undefined, |scope| {
            let args = Args::from_raw(ctx, argc, argv);
            let level = match method {
                ConsoleMethod::Plain(level) => level,
                ConsoleMethod::Ignored => return Ok(undefined),
                _ => {
                    // The label is converted, and its errors thrown, whether
                    // or not anyone listens.
                    let first = args.get(0);
                    let label = if first.is_undefined() { "default".to_owned() } else { first.to_string()? };
                    let Some((level, message)) = console_label_call(scope.realm, method, label) else {
                        return Ok(undefined);
                    };
                    let Some(hooks) = scope.realm.engine.hooks() else { return Ok(undefined) };
                    let mut values = vec![scope.string(&message)];
                    // timeLog's further arguments follow its message.
                    if method == ConsoleMethod::TimeLog && level == ConsoleLevel::Log {
                        values.extend(args.iter().skip(1));
                    }
                    console_notify(&*hooks, &scope.realm(), level, &values);
                    return Ok(undefined);
                }
            };
            let Some(hooks) = scope.realm.engine.hooks() else { return Ok(undefined) };
            let skip = if level == ConsoleLevel::Assert {
                if args.get(0).to_bool() {
                    return Ok(undefined);
                }
                1
            } else {
                0
            };
            // Arguments stay rooted by the caller's frame.
            let values: Vec<Value<'_>> = args.iter().skip(skip).collect();
            console_notify(&*hooks, &scope.realm(), level, &values);
            Ok(undefined)
        })
    }
}

fn install_rejection_tracking(scope: &Scope<'_>) -> JsResult<()> {
    let Some(set) = sys::spi::get().set_unhandled_rejection_callback else {
        return Ok(());
    };
    crate::rejections::install(scope.realm.global_ctx()?);
    let f = scope.function("unhandledRejection", |s, _this, args| {
        // With rejection hooks and the tracker (patch 0036) the promise is reported from a task.
        if crate::rejections::about_to_notify(s, args.get(0), args.get(1)) {
            return Ok(s.undefined());
        }
        let canceled = if let Some(handler) = s.realm.unhandled_rejection_handler.get() {
            match handler(s, args.get(0), args.get(1)) {
                Ok(canceled) => canceled,
                Err(error) => {
                    s.report_exception(&error);
                    false
                }
            }
        } else {
            false
        };
        if !canceled {
            if let Some(h) = s.realm.engine.hooks() {
                let details = JsException::from_value(s, args.get(1));
                h.unhandled_rejection(&s.realm(), &details);
            }
        }
        Ok(s.undefined())
    })?;
    let mut exc = ptr::null();
    unsafe { set(scope.realm.global_ctx()?, f.raw, &mut exc) };
    check(scope.ctx, exc)
}

unsafe extern "C" fn module_fetch(
    _userdata: *mut c_void,
    ctx: sys::JSGlobalContextRef,
    identifier: sys::JSStringRef,
    module_type: std::os::raw::c_int,
    resolve: sys::JSObjectRef,
    reject: sys::JSObjectRef,
) {
    unsafe {
        class::guard(ctx as sys::JSContextRef, ptr::null_mut(), (), |scope| {
            let realm = scope.realm;
            let key = crate::string::to_rust_string(identifier);
            let origin = realm.origin.borrow().clone();
            let url = remap_module_url(&key, origin.as_deref());
            let source_url = realm.inline_module_bases.borrow().get(&key).cloned().unwrap_or_else(|| key.clone());
            // Valid only inside this callback (patch 0039).
            let referrer = sys::modules::pyro_jsc_module_fetch_referrer(ctx as sys::JSContextRef);
            let referrer = (!referrer.is_null()).then(|| JsString::from_raw_owned(referrer).to_string());
            let request = ModuleRequest {
                url: url.clone(),
                ty: ModuleType::from_raw(module_type),
                key,
                source_url,
                referrer,
                realm: Rc::downgrade(realm),
                resolve: Persistent::new(scope, Value::from_raw(scope.ctx, resolve as sys::JSValueRef)),
                reject: Persistent::new(scope, Value::from_raw(scope.ctx, reject as sys::JSValueRef)),
                done: false,
            };
            if request.ty == ModuleType::JavaScript {
                let inline = realm.inline_modules.borrow_mut().remove(&request.key);
                if let Some(src) = inline {
                    return request.resolve(scope, &src);
                }
            }
            let fetcher = realm.module_fetcher.borrow().clone();
            let base_url = request
                .referrer_url()
                .or_else(|| fetcher.as_ref().and_then(|f| f.document_base_url(&scope.realm())))
                .unwrap_or_default();
            if !base_url.is_empty() {
                let mut resolved = realm.resolved_modules.borrow_mut();
                let entry = (base_url, url.clone());
                if !resolved.contains(&entry) {
                    resolved.push(entry);
                }
            }
            match fetcher {
                Some(f) => {
                    f.fetch(&scope.realm(), url, request);
                    Ok(())
                }
                None => request.reject(scope, &JsError::Type("module loading is not configured for this realm".into())),
            }
        })
    }
}

unsafe extern "C" fn module_base_url(ctx: sys::JSGlobalContextRef) -> sys::JSStringRef {
    let mut url = None;
    unsafe {
        class::guard(ctx as sys::JSContextRef, ptr::null_mut(), (), |scope| {
            let fetcher = scope.realm.module_fetcher.borrow().clone();
            url = fetcher.and_then(|f| f.document_base_url(&scope.realm()));
            Ok(())
        });
        // Retained for the caller; `JsString` releases its own reference.
        url.map_or(ptr::null_mut(), |url| sys::JSStringRetain(JsString::new(&url).as_raw()))
    }
}

/// JSC resolves root-relative specifiers ("/x.js") against `file:///`; map
/// exactly those (empty file authority) to the page origin. Other URLs,
/// including `file://host/...`, are returned unchanged.
pub(crate) fn remap_module_url(key: &str, origin: Option<&str>) -> String {
    match (origin, key.strip_prefix("file:///")) {
        (Some(origin), Some(rest)) if !origin.starts_with("file:") && origin != "null" => {
            format!("{}/{}", origin.trim_end_matches('/'), rest)
        }
        _ => key.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::{module_source_with_url, remap_module_url};

    /// Every realm evaluates helpers.js: as ASCII it is an 8-bit JSC string
    /// made without transcoding (`JsString::new`), lexed and hashed at its size.
    #[test]
    fn helpers_source_is_ascii() {
        let at = super::HELPERS_JS.find(|c: char| !c.is_ascii());
        assert!(at.is_none(), "non-ASCII character at byte {at:?} of helpers.js (escape it)");
        let at = super::HELPERS_COLD_JS.find(|c: char| !c.is_ascii());
        assert!(at.is_none(), "non-ASCII character at byte {at:?} of helpers_cold.js (escape it)");
    }

    #[test]
    fn module_source_url_is_encoded_as_a_javascript_string() {
        let source = module_source_with_url("export {}", "https://site.test/a\"b\u{2028}.js");
        assert_eq!(source, "import.meta.url = \"https://site.test/a\\\"b\\u2028.js\";\nexport {}");
    }

    #[test]
    fn module_url_remapping_only_touches_root_relative_file_urls() {
        let o = Some("https://site.test");
        assert_eq!(remap_module_url("file:///c.js?x#y", o), "https://site.test/c.js?x#y");
        assert_eq!(remap_module_url("file://attacker.test/a.js", o), "file://attacker.test/a.js");
        assert_eq!(remap_module_url("https://cdn.test/a.js", o), "https://cdn.test/a.js");
        assert_eq!(remap_module_url("file:///c.js", Some("file://")), "file:///c.js");
        assert_eq!(remap_module_url("file:///c.js", Some("null")), "file:///c.js");
        assert_eq!(remap_module_url("file:///c.js", None), "file:///c.js");
    }
    struct Probe;
    impl crate::JsClass for Probe {
        const NAME: &'static str = "MemberRealmProbe";
        type Data = ();
        type Parent = crate::NoParent;
        fn define(def: &mut crate::ClassDef<Self>) {
            def.constructor(0, |s, target, _| s.wrap_new::<Self>((), target, None));
            def.method("one", 0, |s, _, _| Ok(s.number(1.0)));
        }
    }

    /// The member payloads that hold `inner` as their realm, wherever they are.
    fn payloads_holding(engine: &crate::Engine, realm: &super::RealmInner, inner: *const super::RealmInner) -> usize {
        let holds = |p: &super::class::MemberPayload| {
            unsafe { (*p.realm.as_ptr()).as_ref() }.is_some_and(|w| w.as_ptr() == inner)
        };
        let owned = realm.member_fns.borrow().iter().filter(|p| holds(p)).count();
        let kept = engine.inner.member_payloads.borrow().iter().filter(|p| holds(p)).count();
        owned + kept + engine.inner.retired_payloads().filter(|&p| holds(unsafe { &*p })).count()
    }

    /// Disposing a realm clears the realm its member payloads hold
    /// (`RealmInner::member_fns`), so they do not keep its allocation, and its
    /// functions still throw rather than run.
    #[test]
    fn disposed_realm_member_payloads_drop_their_realm() {
        let engine = crate::Engine::new().unwrap();
        engine.register::<Probe>();
        let keep = engine.create_realm(Default::default()).unwrap();
        let realm = engine.create_realm(Default::default()).unwrap();
        let ptr = std::rc::Rc::as_ptr(&realm.inner);
        {
            let s = realm.scope().unwrap();
            assert_eq!(s.eval("new MemberRealmProbe().one()", None, 1).unwrap().to_number().unwrap(), 1.0);
            let f = s.eval("MemberRealmProbe.prototype.one", None, 1).unwrap();
            keep.scope().unwrap().global().set("foreign", f).unwrap();
        }
        let patched = crate::sys::spi::get().make_function_with_data.is_some();
        let held = payloads_holding(&engine, &realm.inner, ptr);
        assert_eq!(held > 0, patched);
        assert_eq!(realm.inner.member_fns.borrow().len(), held);
        let weak = std::rc::Rc::downgrade(&realm.inner);
        realm.dispose();
        assert_eq!(payloads_holding(&engine, &realm.inner, ptr), 0);
        assert!(realm.inner.member_fns.borrow().is_empty());
        drop(realm);
        assert!(weak.upgrade().is_none());
        let s = keep.scope().unwrap();
        assert!(s
            .eval("try { foreign.call(new MemberRealmProbe()); false } catch (e) { true }", None, 1)
            .unwrap()
            .to_bool());
    }

    #[inline(never)]
    fn realm_with_a_held_member(engine: &crate::Engine, keep: &crate::Realm) -> usize {
        let realm = engine.create_realm(Default::default()).unwrap();
        let s = realm.scope().unwrap();
        assert_eq!(s.eval("new MemberRealmProbe().one()", None, 1).unwrap().to_number().unwrap(), 1.0);
        let f = s.eval("MemberRealmProbe.prototype.one", None, 1).unwrap();
        keep.scope().unwrap().global().set("foreign", f).unwrap();
        let n = realm.inner.member_fns.borrow().len();
        drop(s);
        realm.dispose();
        n
    }

    #[inline(never)]
    fn overwrite_dead_stack() -> u64 {
        let mut junk = [0u64; 16 * 1024];
        for (i, slot) in junk.iter_mut().enumerate() {
            *slot = std::hint::black_box(i as u64);
        }
        std::hint::black_box(junk.iter().sum())
    }

    /// A disposed realm's member payloads are freed once its global object
    /// is dead, and not before: a function of it held elsewhere keeps the
    /// global, and must still find its payload when called.
    #[test]
    fn disposed_realm_member_payloads_go_with_its_global() {
        let engine = crate::Engine::new().unwrap();
        engine.register::<Probe>();
        if crate::sys::spi::get().make_function_with_data.is_none() || crate::sys::spi::get().weak().is_none() {
            return;
        }
        let keep = engine.create_realm(Default::default()).unwrap();
        let n = realm_with_a_held_member(&engine, &keep);
        assert!(n > 0);
        let retired = || engine.inner.retired_payloads().count();
        for _ in 0..3 {
            engine.collect_garbage_now();
            engine.drain_finalized();
        }
        assert_eq!(retired(), n, "a held function keeps its realm's payloads");
        // Called, it finds its payload, and throws as a disposed realm's function.
        assert!(keep
            .scope()
            .unwrap()
            .eval("try { foreign.call(new MemberRealmProbe()); false } catch (e) { true }", None, 1)
            .unwrap()
            .to_bool());
        keep.scope().unwrap().eval("foreign = undefined", None, 1).unwrap();
        overwrite_dead_stack();
        for _ in 0..6 {
            engine.collect_garbage_now();
            engine.drain_finalized();
            if retired() == 0 {
                break;
            }
        }
        assert_eq!(retired(), 0, "the payloads outlived their realm's global");
        assert_eq!(engine.inner.member_payloads.borrow().len(), 0);
    }

    /// A function of a disposed realm is "gone" to every other realm; live
    /// realms' functions, and the caller's own, are not.
    #[test]
    fn object_realm_gone_tells_disposed_realms_functions() {
        if crate::sys::spi::get().get_object_global_context.is_none() {
            return;
        }
        let engine = crate::Engine::new().unwrap();
        let keep = engine.create_realm(Default::default()).unwrap();
        let other = engine.create_realm(Default::default()).unwrap();
        let f = other.scope().unwrap().eval("Function('')", None, 1).unwrap();
        keep.scope().unwrap().global().set("foreign", f).unwrap();
        let gone = |realm: &crate::Realm, src: &str| {
            let s = realm.scope().unwrap();
            let value = s.eval(src, None, 1).unwrap();
            s.object_realm_gone(value.as_object().unwrap())
        };
        assert!(!gone(&keep, "foreign"));
        assert!(!gone(&keep, "Function('')"));
        other.dispose();
        assert!(gone(&keep, "foreign"));
        assert!(!gone(&keep, "Function('')"));
    }

    #[test]
    fn module_prefix_fast_path_matches_json_escaping() {
        for url in [
            "http://127.0.0.1:5173/src/main.tsx?t=123",
            "https://example.com/a/b/c.js#hash",
            "http://example.com/with\"quote\\slash\nnewline\u{2028}ls\u{2029}ps\u{e9}",
            "http://example.com/\x00\x1f\x7f",
            "",
        ] {
            let expected = format!(
                "import.meta.url = {};\n",
                serde_json::to_string(url).unwrap().replace('\u{2028}', "\\u2028").replace('\u{2029}', "\\u2029")
            );
            assert_eq!(super::module_prefix(url), expected, "{url:?}");
        }
    }

    struct LazyFoo;
    impl crate::JsClass for LazyFoo {
        const NAME: &'static str = "LazyFoo";
        type Data = ();
        type Parent = crate::NoParent;
        fn define(def: &mut crate::ClassDef<Self>) {
            def.constructor(0, |s, target, _| s.wrap_new::<Self>((), target, None));
        }
    }
    struct LazyBar;
    impl crate::JsClass for LazyBar {
        const NAME: &'static str = "LazyBar";
        type Data = ();
        type Parent = crate::NoParent;
        fn define(_def: &mut crate::ClassDef<Self>) {}
    }
    struct LazyBaz;
    impl crate::JsClass for LazyBaz {
        const NAME: &'static str = "LazyBaz";
        type Data = ();
        type Parent = crate::NoParent;
        fn define(_def: &mut crate::ClassDef<Self>) {}
    }

    #[test]
    fn lazy_exposed_interfaces_behave_as_data_properties() {
        let engine = crate::Engine::new().unwrap();
        engine.register::<LazyFoo>();
        engine.register::<LazyBar>();
        engine.register::<LazyBaz>();
        let realm = engine.create_realm(Default::default()).unwrap();
        let s = realm.scope().unwrap();
        let ok = s
            .eval(
                "(() => {
                    if (!('LazyFoo' in globalThis)) throw new Error('missing in globalThis');
                    if (!Object.getOwnPropertyNames(globalThis).includes('LazyFoo')) throw new Error('missing ownPropName');
                    if (Object.keys(globalThis).includes('LazyFoo')) throw new Error('unexpectedly enumerable');
                    const d = Object.getOwnPropertyDescriptor(globalThis, 'LazyFoo');
                    if (!d || !('value' in d) || d.get || d.set) throw new Error('not a data descriptor');
                    if (!d.writable || d.enumerable || !d.configurable) throw new Error('wrong attributes');
                    const a = globalThis.LazyFoo;
                    const b = LazyFoo;
                    if (a !== b || a !== d.value) throw new Error('identity mismatch');
                    globalThis.LazyBar = 123;
                    if (globalThis.LazyBar !== 123) throw new Error('overwrite before first read failed');
                    if (!delete globalThis.LazyBaz) throw new Error('delete before first read failed');
                    if ('LazyBaz' in globalThis) throw new Error('still present after delete');
                    return true;
                })()",
                None,
                1,
            )
            .unwrap();
        assert!(ok.to_bool());
    }
}
