//! In-memory Web Storage. Embedders share a local namespace per browser
//! context and a session namespace per top-level page across navigations.
//! No disk persistence. A change queues a `storage` event (StorageEvent) on
//! every other page attached to the same namespace whose document has the
//! same origin (`broadcast`); the changing document gets none.
//!
//! Opaque origins (e.g. a CDP-created `about:blank` without an inherited
//! origin, `data:` documents): upstream Lightpanda hands every origin key a
//! bucket, so `localStorage` never throws; Chrome throws SecurityError. For
//! upstream compatibility we give such a document its own ephemeral
//! local/session areas instead (documented Chrome deviation). They are shared
//! only by the worlds of that document — never through a common "null"
//! bucket or with other documents, pages or contexts — and are discarded on
//! document replacement or disposal. A `Storage` object retained across the
//! discard reads as empty (length 0, no keys) and throws InvalidStateError on
//! `setItem`/named assignment; old contents never remain reachable. Other
//! opaque-origin restrictions (e.g. IndexedDB) are unchanged.

use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use pyro_js::{ClassDef, IdentityKey, JsClass, JsError, JsResult, NoParent, Scope, Value};
use rustc_hash::FxHashMap;

use crate::page::PageDom;
use crate::util::to_u32;

/// A key or value as JavaScript holds it: UTF-16 code units, lone surrogates
/// included (`storage.setItem("\uD800", ..)` round-trips exactly, as the
/// WPT storage_setitem tests require); a Rust `String` would replace them with
/// U+FFFD.
type Wtf16 = Vec<u16>;

fn wtf16(s: &str) -> Wtf16 {
    s.encode_utf16().collect()
}

fn lossy(units: &[u16]) -> String {
    String::from_utf16_lossy(units)
}

/// ToString of a JS value kept as UTF-16 (may run user `toString`). A
/// string's units are read in place (patched JSC).
fn dom_wtf16(v: Value<'_>) -> JsResult<Wtf16> {
    if let Some(units) = v.string_units() {
        return Ok(units.to_units().into_vec());
    }
    Ok(v.to_js_string()?.utf16().to_vec())
}

fn with_wtf16<R>(v: Value<'_>, f: impl FnOnce(&[u16]) -> R) -> JsResult<R> {
    if let Some(units) = v.string_units() {
        return Ok(f(&units.to_units()));
    }
    let js_str = v.to_js_string()?;
    Ok(f(js_str.utf16()))
}
}

fn js_wtf16<'s>(s: &Scope<'s>, units: &[u16]) -> Value<'s> {
    s.string_utf16(units)
}

static NEXT_AREA: AtomicU64 = AtomicU64::new(1);
/// Chromium's per-origin quota: 10 MiB of keys and values counted as UTF-16
/// (2 bytes per code unit), about 5.2 M characters, so a 5 M character value
/// fits.
const DEFAULT_QUOTA: usize = 10 * 1024 * 1024;

struct Area {
    id: u64,
    entries: Vec<Option<(Wtf16, Wtf16)>>,
    index: FxHashMap<Wtf16, usize>,
    count: usize,
    bytes: usize,
    quota: usize,
    /// Set when an opaque-origin document's area is discarded: contents are
    /// dropped and retained `Storage` wrappers read as empty and reject writes.
    retired: bool,
}

impl Area {
    fn len(&self) -> usize {
        self.count
    }

    fn is_empty(&self) -> bool {
        self.count == 0
    }

    fn key_at(&self, index: usize) -> Option<&[u16]> {
        if self.entries.len() == self.count {
            self.entries.get(index).and_then(|e| e.as_ref()).map(|(k, _)| k.as_slice())
        } else {
            self.entries.iter().flatten().nth(index).map(|(k, _)| k.as_slice())
        }
    }

    fn clear_entries(&mut self) {
        self.entries.clear();
        self.index.clear();
        self.count = 0;
        self.bytes = 0;
    }

    fn reset_entries(&mut self) {
        self.entries = Vec::new();
        self.index = FxHashMap::default();
        self.count = 0;
        self.bytes = 0;
    }

    fn compact_if_sparse(&mut self) {
        if self.entries.len() > 64 && self.count.saturating_mul(2) <= self.entries.len() {
            let mut entries = Vec::with_capacity(self.count);
            self.index.clear();
            for entry in self.entries.drain(..).flatten() {
                let slot = entries.len();
                self.index.insert(entry.0.clone(), slot);
                entries.push(Some(entry));
            }
            self.entries = entries;
        }
    }

    fn get(&self, key: &[u16]) -> Option<&[u16]> {
        let &slot = self.index.get(key)?;
        self.entries.get(slot)?.as_ref().map(|(_, v)| v.as_slice())
    }

    fn set_slices(&mut self, key: &[u16], value: &[u16]) -> JsResult<()> {
        if self.retired {
            return Err(JsError::dom(
                "InvalidStateError",
                "This storage area was discarded with its opaque-origin document.",
            ));
        }
        let existing = self.index.get(key).copied();
        let old_bytes = existing.and_then(|i| self.entries[i].as_ref()).map_or(0, |(k, v)| entry_bytes(k, v));
        let bytes = self.bytes.saturating_sub(old_bytes).saturating_add(entry_bytes(key, value));
        if bytes > self.quota {
            return Err(JsError::dom("QuotaExceededError", "The storage quota has been exceeded."));
        }
        match existing {
            Some(i) => {
                if let Some(entry) = self.entries[i].as_mut() {
                    entry.1.clear();
                    entry.1.extend_from_slice(value);
                }
            }
            None => {
                let slot = self.entries.len();
                let owned_key = key.to_vec();
                self.index.insert(owned_key.clone(), slot);
                self.entries.push(Some((owned_key, value.to_vec())));
                self.count += 1;
            }
        }
        self.bytes = bytes;
        Ok(())
    }

    fn seed_entry(&mut self, key: Wtf16, value: Wtf16) {
        if let Some(&i) = self.index.get(&key) {
            if let Some(entry) = self.entries[i].as_mut() {
                self.bytes = self.bytes.saturating_sub(entry_bytes(&entry.0, &entry.1));
                entry.1 = value.clone();
                self.bytes = self.bytes.saturating_add(entry_bytes(&key, &value));
            }
            return;
        }
        let slot = self.entries.len();
        self.bytes = self.bytes.saturating_add(entry_bytes(&key, &value));
        self.index.insert(key.clone(), slot);
        self.entries.push(Some((key, value)));
        self.count += 1;
    }

    fn remove(&mut self, key: &[u16]) {
        if let Some(slot) = self.index.remove(key) {
            if let Some((k, v)) = self.entries[slot].take() {
                self.count -= 1;
                self.bytes -= entry_bytes(&k, &v);
                self.compact_if_sparse();
            }
        }
    }
}

fn entry_bytes(key: &[u16], value: &[u16]) -> usize {
    (key.len() + value.len()).saturating_mul(2)
}

/// Entries every new local-storage namespace starts with (the `serve
/// --local-storage` preload): per tuple origin, key/value pairs in order.
/// Built once per process and shared by every browser thread; each context
/// gets its own copy of the entries, so pages never see another context's
/// writes. Seeding bypasses the quota (the operator chose the data); later
/// writes are checked against the quota including the seeded bytes.
#[derive(Clone, Debug, Default)]
pub struct StorageSeed(Arc<SeedEntries>);

/// Per origin (storage key form), the key/value pairs in order.
type SeedEntries = Vec<(String, Vec<(String, String)>)>;

impl StorageSeed {
    /// `origins`: (origin or URL, entries). Each origin is normalized to the
    /// storage key form (`scheme://host[:port]`); an opaque origin such as a
    /// `data:` URL is an error. Repeated origins merge; a repeated key within
    /// one origin keeps the last value.
    pub fn new(origins: SeedEntries) -> Result<Self, String> {
        let mut out: SeedEntries = Vec::new();
        for (origin, entries) in origins {
            let key = seed_origin(&origin)?;
            let slot = match out.iter_mut().find(|(o, _)| *o == key) {
                Some((_, slot)) => slot,
                None => {
                    out.push((key, Vec::new()));
                    &mut out.last_mut().expect("just pushed").1
                }
            };
            for (k, v) in entries {
                match slot.iter_mut().find(|(sk, _)| *sk == k) {
                    Some((_, sv)) => *sv = v,
                    None => slot.push((k, v)),
                }
            }
        }
        Ok(Self(Arc::new(out)))
    }

    pub fn is_empty(&self) -> bool {
        self.0.iter().all(|(_, entries)| entries.is_empty())
    }

    /// (origin, entry count) per seeded origin.
    pub fn summary(&self) -> Vec<(String, usize)> {
        self.0.iter().map(|(o, e)| (o.clone(), e.len())).collect()
    }
}

/// The storage origin key for an origin or URL string.
fn seed_origin(text: &str) -> Result<String, String> {
    let url = url::Url::parse(text.trim()).map_err(|e| format!("'{text}': not an origin or URL ({e})"))?;
    match url.origin() {
        url::Origin::Tuple(..) => Ok(url.origin().ascii_serialization()),
        url::Origin::Opaque(_) => Err(format!("'{text}': opaque origins have no local storage")),
    }
}

struct Namespace {
    indexed_db: crate::indexeddb::Namespace,
    caches: crate::cache_storage::Namespace,
    opfs: crate::opfs::Namespace,
    buckets: crate::storage_buckets::catalog::Catalog,
    origins: RefCell<FxHashMap<String, Rc<RefCell<Area>>>>,
    quota: usize,
    /// Pages attached to this namespace (`PageDom::set_storage_namespaces`):
    /// the candidates for `storage` events.
    pages: RefCell<Vec<Weak<PageDom>>>,
}

/// Storage partition owned by a browser context (local) or top-level page
/// (session). Clone to share across documents; create a new handle to isolate.
#[derive(Clone)]
pub struct StorageNamespace(Rc<Namespace>);

impl Default for StorageNamespace {
    fn default() -> Self {
        Self::with_quota(DEFAULT_QUOTA)
    }
}

impl StorageNamespace {
    /// Per-origin quota in UTF-16 bytes, including keys and values.
    pub fn with_quota(bytes: usize) -> Self {
        Self(Rc::new(Namespace {
            indexed_db: Default::default(),
            caches: Default::default(),
            opfs: Default::default(),
            buckets: Default::default(),
            origins: RefCell::new(FxHashMap::default()),
            quota: bytes,
            pages: RefCell::new(Vec::new()),
        }))
    }

    /// Workers share their owner's context storage, with a fresh Web Storage
    /// namespace (workers do not expose localStorage or sessionStorage).
    pub(crate) fn with_shared(
        indexed_db: crate::indexeddb::Namespace,
        caches: crate::cache_storage::Namespace,
        opfs: crate::opfs::Namespace,
        buckets: crate::storage_buckets::catalog::Catalog,
    ) -> Self {
        let namespace = Self::default();
        let mut inner = Rc::try_unwrap(namespace.0).ok().expect("fresh namespace");
        inner.indexed_db = indexed_db;
        inner.caches = caches;
        inner.opfs = opfs;
        inner.buckets = buckets;
        Self(Rc::new(inner))
    }

    /// A clone of this namespace whose Web Storage areas hold a point-in-time snapshot of `self`
    /// while sharing the origin-keyed persistent stores (`IndexedDB`, `CacheStorage`, `OPFS`,
    /// `StorageBuckets`). Used to seed a prerender's isolated `sessionStorage`.
    pub fn clone_snapshot(&self) -> Self {
        let ns = Self::with_shared(
            self.0.indexed_db.clone(),
            self.0.caches.clone(),
            self.0.opfs.clone(),
            self.0.buckets.clone(),
        );
        {
            let mut dst = ns.0.origins.borrow_mut();
            for (origin, area) in self.0.origins.borrow().iter() {
                let src = area.borrow();
                dst.insert(
                    origin.clone(),
                    Rc::new(RefCell::new(Area {
                        id: NEXT_AREA.fetch_add(1, Ordering::Relaxed),
                        entries: src.entries.clone(),
                        index: src.index.clone(),
                        count: src.count,
                        bytes: src.bytes,
                        quota: src.quota,
                        retired: src.retired,
                    })),
                );
            }
        }
        ns
    }

    /// A namespace with the default quota holding a copy of `seed`'s entries.
    pub fn seeded(seed: &StorageSeed) -> Self {
        let namespace = Self::default();
        namespace.seed(seed);
        namespace
    }

    /// Writes `seed`'s entries into this namespace (existing keys are
    /// overwritten, other keys kept). No `storage` events: the namespace is
    /// expected to be fresh, and seeding is not a script-visible change.
    pub fn seed(&self, seed: &StorageSeed) {
        for (origin, entries) in seed.0.iter() {
            if entries.is_empty() {
                continue;
            }
            let area = self.area(origin.clone());
            let mut area = area.borrow_mut();
            for (key, value) in entries {
                area.seed_entry(wtf16(key), wtf16(value));
            }
        }
    }

    /// The value stored for `key` under `origin` (storage key form), if any;
    /// lone surrogates read as U+FFFD. Does not create an area for an unknown
    /// origin.
    pub fn get(&self, origin: &str, key: &str) -> Option<String> {
        let area = self.0.origins.borrow().get(origin)?.clone();
        let value = area.borrow().get(&wtf16(key)).map(lossy);
        value
    }

    /// Bounce Tracking Mitigations: removes everything stored by the origins at `site` (a registrable
    /// domain): Web Storage, IndexedDB databases no connection holds, Cache Storage, the origin private
    /// file system and named storage buckets. Returns whether anything was there.
    pub fn clear_site(&self, site: &str) -> bool {
        self.clear_matching(
            |origin| crate::bounce_tracking::site_of_url(origin).as_deref() == Some(site),
            |namespace| {
                namespace.indexed_db.clear_site(site)
                    | namespace.caches.clear_site(site)
                    | namespace.opfs.clear_site(site)
                    | namespace.buckets.delete_site(site)
            },
        )
    }

    /// `Clear-Site-Data: "storage"` (https://w3c.github.io/webappsec-clear-site-data/#clear-storage): removes
    /// everything the one origin `origin` (serialized) stored here: Web Storage, IndexedDB databases no
    /// connection holds, Cache Storage, the origin private file system and storage buckets (of every top-level
    /// site it is embedded in). Never another origin's, not even a sibling subdomain's. Returns whether anything
    /// was there.
    pub fn clear_origin(&self, origin: &str) -> bool {
        self.clear_matching(
            |o| o == origin,
            |namespace| {
                namespace.indexed_db.clear_origin(origin)
                    | namespace.caches.clear_origin(origin)
                    | namespace.opfs.clear_origin(origin)
                    | namespace.buckets.delete_origin(origin)
            },
        )
    }

    fn clear_matching(&self, matches: impl Fn(&str) -> bool, backends: impl Fn(&Namespace) -> bool) -> bool {
        let mut cleared = false;
        for (origin, area) in self.0.origins.borrow().iter() {
            if !matches(&origin[..]) {
                continue;
            }
            // (An area script is reading right now is left: the run is a task of its own, so none is.)
            if let Ok(mut area) = area.try_borrow_mut() {
                cleared |= !area.is_empty();
                area.reset_entries();
            }
        }
        cleared |= backends(&*self.0);
        cleared
    }

    /// UTF-16 bytes stored under `origin` (keys and values), as counted
    /// against the quota; `navigator.storage.estimate()` reports it.
    pub(crate) fn usage(&self, origin: &str) -> usize {
        self.0.origins.borrow().get(origin).map_or(0, |area| area.borrow().bytes)
    }

    /// Registers a page that uses this namespace (for `storage` events).
    pub(crate) fn attach(&self, page: &Rc<PageDom>) {
        let mut pages = self.0.pages.borrow_mut();
        pages.retain(|p| p.strong_count() > 0);
        if !pages.iter().any(|p| p.as_ptr() == Rc::as_ptr(page)) {
            pages.push(Rc::downgrade(page));
        }
    }

    fn same(&self, other: &StorageNamespace) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }

    pub(crate) fn indexed_db(&self) -> crate::indexeddb::Namespace {
        self.0.indexed_db.clone()
    }

    pub(crate) fn caches(&self) -> crate::cache_storage::Namespace {
        self.0.caches.clone()
    }

    pub(crate) fn opfs(&self) -> crate::opfs::Namespace {
        self.0.opfs.clone()
    }

    pub(crate) fn buckets(&self) -> crate::storage_buckets::catalog::Catalog {
        self.0.buckets.clone()
    }

    pub(crate) fn opfs_usage(&self, origin: &str) -> u64 {
        self.0.opfs.usage(origin)
    }

    fn area(&self, origin: String) -> Rc<RefCell<Area>> {
        self.0.origins.borrow_mut().entry(origin).or_insert_with(|| self.new_area()).clone()
    }

    /// A fresh area outside the origin map (opaque-origin documents).
    fn new_area(&self) -> Rc<RefCell<Area>> {
        Rc::new(RefCell::new(Area {
            id: NEXT_AREA.fetch_add(1, Ordering::Relaxed),
            entries: Vec::new(),
            index: FxHashMap::default(),
            count: 0,
            bytes: 0,
            quota: self.0.quota,
            retired: false,
        }))
    }
}

/// A `Storage` object: its area, and for a tuple origin what a change must
/// notify (the page holding it, local or session, the origin).
pub struct StorageData(Rc<RefCell<Area>>, Option<Source>);

struct Source {
    page: Weak<PageDom>,
    session: bool,
    origin: String,
}

impl StorageData {
    fn area(&self) -> Rc<RefCell<Area>> {
        if let Some(source) = &self.1 {
            if source.session {
                if let Some(page) = source.page.upgrade() {
                    let ss = page.session_storage.borrow();
                    if let Some(area) = ss.0.origins.borrow().get(&source.origin) {
                        return area.clone();
                    }
                    return ss.area(source.origin.clone());
                }
            }
        }
        self.0.clone()
    }

    /// Whether another page shares this storage namespace and could observe a
    /// `storage` event. When false (single-page case), `setItem`/`removeItem`
    /// skip cloning `old` and UTF-16 -> UTF-8 conversion for broadcast.
    fn has_other_pages(&self) -> bool {
        let Some(source) = &self.1 else { return false };
        let Some(page) = source.page.upgrade() else { return false };
        let ns = if source.session { page.session_storage.borrow() } else { page.local_storage.borrow() };
        let has_others = ns.0.pages.borrow().len() > 1;
        has_others
    }

    /// Queues `storage` events for a change: `key` None for clear(). Event
    /// fields are Rust strings, so lone surrogates reach listeners as U+FFFD.
    fn changed(&self, key: Option<&[u16]>, old: Option<&[u16]>, new: Option<&[u16]>) {
        if let Some(source) = &self.1 {
            broadcast(source, key.map(lossy), old.map(lossy), new.map(lossy));
        }
    }
}

/// HTML "broadcast": every other page sharing the namespace whose document
/// has `origin` gets a trusted `storage` event on its window, in a task.
fn broadcast(source: &Source, key: Option<String>, old: Option<String>, new: Option<String>) {
    let Some(page) = source.page.upgrade() else { return };
    let namespace =
        if source.session { page.session_storage.borrow().clone() } else { page.local_storage.borrow().clone() };
    let url = page.dom.borrow().document_data(page.document()).map(|d| d.url.to_string()).unwrap_or_default();
    let targets: Vec<Rc<PageDom>> = namespace.0.pages.borrow().iter().filter_map(Weak::upgrade).collect();
    for target in targets {
        if Rc::ptr_eq(&target, &page) || target.is_disposed() {
            continue;
        }
        let ns = if source.session {
            target.session_storage.borrow().clone()
        } else {
            target.local_storage.borrow().clone()
        };
        if !ns.same(&namespace) {
            continue;
        }
        // `source.origin` is the storage key: a partitioned frame hears only its own partition's
        // changes (as `window.localStorage` ones), and a document that took an unpartitioned area
        // through a `StorageAccessHandle` hears that area's (with the handle's Storage as `storageArea`).
        let own_key = document_origin(&target).map(|origin| partitioned_key(&target, &origin));
        let handle_area = target
            .storage_handles
            .borrow()
            .iter()
            .find(|(session, origin, _)| *session == source.session && *origin == source.origin)
            .map(|(_, _, area)| *area);
        let area = if own_key.as_deref() == Some(source.origin.as_str()) {
            None
        } else if let Some(area) = handle_area {
            Some(area)
        } else {
            continue;
        };
        let (key, old, new, url, session) = (key.clone(), old.clone(), new.clone(), url.clone(), source.session);
        let weak = Rc::downgrade(&target);
        target.post_task(Box::new(move || {
            let Some(target) = weak.upgrade() else { return };
            if target.is_disposed() {
                return;
            }
            let Some(window) = target.window_target() else { return };
            let event = crate::event::EventCore::trusted(
                &target,
                crate::event::EventInterface::StorageEvent,
                "storage",
                false,
                false,
            );
            {
                let mut f = event.fields.borrow_mut();
                f.storage_key = key;
                f.storage_old = old;
                f.storage_new = new;
                f.storage_url = url;
                f.storage_area = Some(match area {
                    Some(area) => crate::event::StorageAreaRef::Handle { session, area },
                    None => crate::event::StorageAreaRef::Window { session },
                });
            }
            crate::target::fire(&target, window, &event);
        }));
    }
}

/// The tuple origin of a page's current document, if any. An explicitly
/// inherited realm origin (about:blank/srcdoc frames, popups) wins over the
/// document URL, as in `tuple_origin`.
pub(crate) fn url_tuple_origin(url: &str) -> Option<String> {
    url::Url::parse(url)
        .ok()
        .map(|url| url.origin())
        .filter(|origin| matches!(origin, url::Origin::Tuple(..)))
        .map(|origin| origin.ascii_serialization())
}

pub(crate) fn document_origin(page: &PageDom) -> Option<String> {
    let url = match page.main_world_realm().and_then(|r| r.origin()) {
        Some(origin) => origin,
        None => page.dom.borrow().document_data(page.document()).ok().map(|d| d.url.to_string())?,
    };
    url_tuple_origin(&url)
}

pub struct Storage;

impl JsClass for Storage {
    const NAME: &'static str = "Storage";
    type Data = StorageData;
    type Parent = NoParent;

    fn define(def: &mut ClassDef<Self>) {
        def.getter("length", |s, data| Ok(s.number(data.area().borrow().len() as f64)));
        def.pure_method("key", 1, |s, data, args| {
            args.require(1, "Storage.key")?;
            let index = to_u32(args.get(0))? as usize;
            Ok(data.area().borrow().key_at(index).map_or(s.null(), |key| js_wtf16(s, key)))
        });
        def.pure_method("getItem", 1, |s, data, args| {
            args.require(1, "Storage.getItem")?;
            let key = dom_wtf16(args.get(0))?;
            Ok(data.area().borrow().get(&key).map_or(s.null(), |v| js_wtf16(s, v)))
        });
        def.method("setItem", 2, |s, data, args| {
            args.require(2, "Storage.setItem")?;
            // Coerce before borrowing; user toString may access the same storage.
            with_wtf16(args.get(0), |key| with_wtf16(args.get(1), |value| set_item_slices(data, key, value)))???;
            Ok(s.undefined())
        });
        def.method("removeItem", 1, |s, data, args| {
            args.require(1, "Storage.removeItem")?;
            let key = dom_wtf16(args.get(0))?;
            remove_item(data, &key);
            Ok(s.undefined())
        });
        def.method("clear", 0, |s, data, _args| {
            let area_rc = data.area();
            let had = {
                let mut area = area_rc.borrow_mut();
                let had = !area.is_empty();
                area.clear_entries();
                had
            };
            if had {
                data.changed(None, None, None);
            }
            Ok(s.undefined())
        });
    }
}

pub(crate) fn install<'s>(s: &Scope<'s>, hooks: Value<'s>) -> JsResult<()> {
    let hooks = hooks.as_object().ok_or_else(|| JsError::Type("missing storage hooks".into()))?;
    let pop = hooks.get_index(0)?.as_object().ok_or_else(|| JsError::Type("missing storage populate hook".into()))?;
    s.after_populate::<Storage>(pop)?;
    // Defer creating the 4 native proxy closures until a realm actually accesses
    // `localStorage` or `sessionStorage`.
    s.keep_value("storage factory", hooks.get_index(1)?);
    s.keep_value("storage unwrap", hooks.get_index(2)?);
    Ok(())
}

fn ensure_storage_proxy<'s>(s: &Scope<'s>) -> JsResult<Option<pyro_js::Object<'s>>> {
    if let Some(wrap) = s.kept_value("storage proxy").and_then(|v| v.as_object()) {
        return Ok(Some(wrap));
    }
    let Some(factory) = s.kept_value("storage factory").and_then(|v| v.as_object()) else {
        return Ok(None);
    };
    let native = s.object();
    native.set_atom(
        "get",
        s.function("get", |s, _, a| {
            let Some(data) = s.unwrap::<Storage>(a.get(0)) else {
                return Err(JsError::Type("Illegal invocation".into()));
            };
            let key = dom_wtf16(a.get(1))?;
            let val = data.area().borrow().get(&key).map_or_else(|| s.null(), |v| js_wtf16(s, v));
            Ok(val)
        })?
        .value(),
    )?;
    native.set_atom(
        "set",
        s.function("set", |s, _, a| {
            let Some(data) = s.unwrap::<Storage>(a.get(0)) else {
                return Err(JsError::Type("Illegal invocation".into()));
            };
            with_wtf16(a.get(1), |key| with_wtf16(a.get(2), |value| set_item_slices(&data, key, value)))???;
            Ok(s.undefined())
        })?
        .value(),
    )?;
    native.set_atom(
        "del",
        s.function("del", |s, _, a| {
            let Some(data) = s.unwrap::<Storage>(a.get(0)) else {
                return Err(JsError::Type("Illegal invocation".into()));
            };
            let key = dom_wtf16(a.get(1))?;
            remove_item(&data, &key);
            Ok(s.undefined())
        })?
        .value(),
    )?;
    native.set_atom(
        "keys",
        s.function("keys", |s, _, a| {
            let Some(data) = s.unwrap::<Storage>(a.get(0)) else {
                return Err(JsError::Type("Illegal invocation".into()));
            };
            let list: Vec<Value<'_>> =
                data.area().borrow().entries.iter().flatten().map(|(k, _)| js_wtf16(s, k)).collect();
            let arr = s.array(&list)?;
            Ok(arr.value())
        })?
        .value(),
    )?;
    let wrap = factory.call(None, &[native.value()])?;
    s.keep_value("storage proxy", wrap);
    Ok(wrap.as_object())
}

fn wrap_proxy<'s>(s: &Scope<'s>, raw: pyro_js::Object<'s>) -> JsResult<Value<'s>> {
    let Some(wrap) = ensure_storage_proxy(s)? else {
        return Ok(raw.value());
    };
    wrap.call(None, &[raw.value()])
}

/// True when `value` is a `Storage` instance (or its WebIDL `Proxy` in `s`'s realm).
pub(crate) fn is_storage<'s>(s: &Scope<'s>, value: Value<'s>) -> bool {
    if s.unwrap::<Storage>(value).is_some() {
        return true;
    }
    let Some(unwrap) = s.kept_value("storage unwrap").and_then(|v| v.as_object()) else {
        return false;
    };
    unwrap.call(None, &[value]).is_ok_and(|raw| s.unwrap::<Storage>(raw).is_some())
}

/// `setItem`: no event when the value is unchanged.
fn set_item_slices(data: &StorageData, key: &[u16], value: &[u16]) -> JsResult<()> {
    let area_rc = data.area();
    if !data.has_other_pages() {
        let mut area = area_rc.borrow_mut();
        if area.get(key) == Some(value) {
            return Ok(());
        }
        return area.set_slices(key, value);
    }
    let old = {
        let area = area_rc.borrow();
        let cur = area.get(key);
        if cur == Some(value) {
            return Ok(());
        }
        cur.map(<[u16]>::to_vec)
    };
    area_rc.borrow_mut().set_slices(key, value)?;
    data.changed(Some(key), old.as_deref(), Some(value));
    Ok(())
}

/// `removeItem`: no event when the key is absent. Returns whether it was present.
fn remove_item(data: &StorageData, key: &[u16]) -> bool {
    let area_rc = data.area();
    if !data.has_other_pages() {
        let mut area = area_rc.borrow_mut();
        let present = area.index.contains_key(key);
        if present {
            area.remove(key);
        }
        return present;
    }
    let old = area_rc.borrow().get(key).map(<[u16]>::to_vec);
    let Some(old) = old else { return false };
    area_rc.borrow_mut().remove(key);
    data.changed(Some(key), Some(&old), None);
    true
}

/// The realm's tuple origin, or `None` when it is opaque. An explicitly
/// inherited realm origin handles about:blank/srcdoc.
pub(crate) fn tuple_origin(s: &Scope<'_>, page: &PageDom) -> Option<String> {
    let url = s.realm().origin().unwrap_or_else(|| {
        page.dom.borrow().document_data(page.document()).map(|d| d.url.to_string()).unwrap_or_default()
    });
    url::Url::parse(&url)
        .ok()
        .map(|url| url.origin())
        .filter(|origin| matches!(origin, url::Origin::Tuple(..)))
        .map(|origin| origin.ascii_serialization())
}

/// Origin key for origin-partitioned storage; opaque realms must not share a
/// common "null" bucket, so they get SecurityError.
pub(crate) fn storage_origin(s: &Scope<'_>, page: &PageDom) -> JsResult<String> {
    tuple_origin(s, page)
        .map(|origin| partitioned_key(page, &origin))
        .ok_or_else(|| JsError::dom("SecurityError", "Storage is unavailable for an opaque origin."))
}

/// Storage Key (https://storage.spec.whatwg.org/#storage-key; storage partitioning, shipped since
/// Chrome 115) of a document as the string the storage namespaces key their areas by: the origin
/// alone for a document with a same-site ancestor chain (it shares the origin's first-party
/// storage), else `origin^top-level-site`: a cross-site embedded frame (or a frame under one, an
/// A-B-A embed's inner A) has a storage of its own for each top-level site, never the first-party
/// one of its origin. (The Storage Access API's handle holds the unpartitioned key.)
pub(crate) fn partitioned_key(page: &PageDom, origin: &str) -> String {
    if page.cookie_site_context() == pyro_net::cookies::SiteContext::CrossSite {
        // (A frame under a top-level document without a site is partitioned under that document.)
        if let Some(top) = page.embedded_top_site() {
            return format!("{origin}^{top}");
        }
    }
    origin.to_owned()
}

/// Per-document ephemeral areas for an opaque-origin document (see module
/// docs). Keyed to the document so a replacement starts empty.
#[derive(Default)]
pub(crate) struct OpaqueStorage(RefCell<Option<OpaqueAreas>>);

/// (document, local area, session area).
type OpaqueAreas = (pyro_dom::NodeId, Rc<RefCell<Area>>, Rc<RefCell<Area>>);

impl OpaqueStorage {
    fn area(&self, page: &PageDom, session: bool) -> Rc<RefCell<Area>> {
        let doc = page.document();
        let mut slot = self.0.borrow_mut();
        if slot.as_ref().is_none_or(|(d, _, _)| *d != doc) {
            let local = page.local_storage.borrow().new_area();
            let session = page.session_storage.borrow().new_area();
            *slot = Some((doc, local, session));
        }
        let (_, local, session_area) = slot.as_ref().expect("set above");
        if session {
            session_area.clone()
        } else {
            local.clone()
        }
    }

    /// Discards the areas (document replacement or page disposal). Wrappers
    /// already handed to script keep their `Rc`, so the areas are emptied and
    /// retired rather than merely detached.
    pub(crate) fn clear(&self) {
        let Some((_, local, session)) = self.0.take() else { return };
        for area in [local, session] {
            let mut area = area.borrow_mut();
            area.reset_entries();
            area.retired = true;
        }
    }
}

/// `StorageAccessHandle.sessionStorage` / `.localStorage` (Storage Access API): the area of the
/// document's origin in its *unpartitioned* storage key, the one a first-party document of the
/// origin uses, not the partitioned one `window.localStorage` of a cross-site frame has. Changes
/// other documents make to it reach this document as `storage` events whose `storageArea` is the
/// returned object (`broadcast`).
pub(crate) fn handle_storage<'s>(s: &Scope<'s>, page: &Rc<PageDom>, session: bool) -> JsResult<Value<'s>> {
    let origin = tuple_origin(s, page)
        .ok_or_else(|| JsError::dom("SecurityError", "Storage is unavailable for an opaque origin."))?;
    let namespace = if session { &page.session_storage } else { &page.local_storage };
    let area = namespace.borrow().area(origin.clone());
    let id = area.borrow().id;
    {
        let mut handles = page.storage_handles.borrow_mut();
        if !handles.iter().any(|(sess, o, i)| *sess == session && *o == origin && *i == id) {
            handles.push((session, origin.clone(), id));
        }
    }
    let key = IdentityKey(page.id() | (1 << 56), id);
    let raw = match s.lookup_identity(key) {
        Some(object) => object,
        None => s.wrap::<Storage>(StorageData(area, Some(Source { page: Rc::downgrade(page), session, origin })), Some(key))?,
    };
    wrap_proxy(s, raw)
}

pub(crate) fn window_storage<'s>(s: &Scope<'s>, page: &Rc<PageDom>, session: bool) -> JsResult<Value<'s>> {
    let (proxy_slot, url_slot) = if session {
        ("sessionStorage proxy", "sessionStorage url")
    } else {
        ("localStorage proxy", "localStorage url")
    };
    let current_url = s.realm().origin().unwrap_or_else(|| {
        page.dom.borrow().document_data(page.document()).map(|d| d.url.to_string()).unwrap_or_default()
    });
    let opaque = page.has_opaque_origin();
    if !opaque && !page.is_disposed() {
        if let (Some(cached_url), Some(proxy)) = (s.kept_value(url_slot), s.kept_value(proxy_slot)) {
            if cached_url.to_string().ok().as_deref() == Some(current_url.as_str()) {
                return Ok(proxy);
            }
        }
    }
    let parsed_origin = url::Url::parse(&current_url)
        .ok()
        .map(|url| url.origin())
        .filter(|origin| matches!(origin, url::Origin::Tuple(..)))
        .map(|origin| origin.ascii_serialization());
    let (area, source) = match parsed_origin {
        Some(origin) => {
            let origin = partitioned_key(page, &origin);
            let namespace = if session { &page.session_storage } else { &page.local_storage };
            let area = namespace.borrow().area(origin.clone());
            (area, Some(Source { page: Rc::downgrade(page), session, origin }))
        }
        None if page.is_disposed() => return Err(JsError::ContextDestroyed),
        // A sandboxed document (opaque origin, no `allow-same-origin`) has no storage, as in
        // Chromium (HTML "obtain a storage bottle map" fails for an opaque origin).
        None if opaque => {
            return Err(JsError::dom(
                "SecurityError",
                format!(
                    "Failed to read the '{}' property from 'Window': The document is sandboxed and lacks the 'allow-same-origin' flag.",
                    if session { "sessionStorage" } else { "localStorage" }
                ),
            ));
        }
        // Opaque-origin areas belong to one document: no other document sees them.
        None => (page.opaque_storage.area(page, session), None),
    };
    let area_id = area.borrow().id;
    let key = IdentityKey(page.id() | (1 << 56), area_id);
    let raw = match s.lookup_identity(key) {
        Some(object) => object,
        None => s.wrap::<Storage>(StorageData(area, source), Some(key))?,
    };
    let proxy = wrap_proxy(s, raw)?;
    if !opaque {
        s.keep_value(proxy_slot, proxy);
        s.keep_value(url_slot, s.string(&current_url));
    }
    Ok(proxy)
}
