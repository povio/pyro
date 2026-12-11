//! Origin-private file systems live in the context's storage partition. This
//! bridge exposes native entries to the per-realm Web IDL wrappers, and keeps
//! write locks owned by lease objects until commit, abort or finalization.

mod store;

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use pyro_js::{
    Args, ClassDef, Engine, JsClass, JsError, JsResult, NoParent, Object, Persistent, RootedVec, Scope, Value,
    WeakRealm,
};

use crate::file::{BlobData, File};
use crate::page::PageDom;
pub(crate) use store::{Handle, Namespace};
use store::{ChangeRecord, Error, Kind, Lease, Mode, Mutation};

static NEXT_OBSERVER_ID: AtomicU64 = AtomicU64::new(1);

struct ObserverSlot {
    realm: WeakRealm,
    page: Weak<PageDom>,
    callback: Persistent,
    wrap: Persistent,
}

thread_local! {
    static OBSERVERS: RefCell<HashMap<u64, ObserverSlot>> = RefCell::new(HashMap::new());
}

fn deliver_observer_records(id: u64, records: Vec<ChangeRecord>) {
    let slot = OBSERVERS.with(|m| {
        let map = m.borrow();
        let entry = map.get(&id)?;
        let realm = entry.realm.upgrade()?;
        let page = entry.page.upgrade()?;
        if realm.is_disposed() || page.is_disposed() || page.is_detached() {
            return None;
        }
        Some((realm, entry.callback.clone(), entry.wrap.clone()))
    });
    let Some((realm, callback, wrap)) = slot else {
        OBSERVERS.with(|m| { m.borrow_mut().remove(&id); });
        return;
    };
    let Ok(s) = realm.scope() else { return };
    let Some(cb) = callback.get(&s).as_object() else { return };
    let Some(wrap_fn) = wrap.get(&s).as_object() else { return };
    let mut js_records = RootedVec::new();
    for rec in records {
        let Ok(root_entry) = wrap_entry(&s, rec.root) else { return };
        let Ok(root_handle) = wrap_fn.call(None, &[root_entry]) else { return };
        let changed_handle = match rec.changed_handle {
            Some(h) => {
                let Ok(e) = wrap_entry(&s, h) else { return };
                match wrap_fn.call(None, &[e]) {
                    Ok(v) => v,
                    Err(_) => return,
                }
            }
            None => s.null(),
        };
        let mut rel_vec = RootedVec::new();
        for comp in &rec.relative_path_components {
            rel_vec.push(&s, s.string(comp));
        }
        let Ok(rel_arr) = s.array(&rel_vec.iter(&s).collect::<Vec<_>>()) else { return };
        let moved_from = match &rec.relative_path_moved_from {
            Some(parts) => {
                let mut mv = RootedVec::new();
                for comp in parts {
                    mv.push(&s, s.string(comp));
                }
                match s.array(&mv.iter(&s).collect::<Vec<_>>()) {
                    Ok(a) => a.value(),
                    Err(_) => return,
                }
            }
            None => s.null(),
        };
        let obj = s.object();
        let _ = obj.set_atom("root", root_handle);
        let _ = obj.set_atom("changedHandle", changed_handle);
        let _ = obj.set_atom("relativePathComponents", rel_arr.value());
        let _ = obj.set_atom("relativePathMovedFrom", moved_from);
        let _ = obj.set_atom("type", s.string(rec.kind.as_str()));
        js_records.push(&s, obj.value());
    }
    let Ok(arr) = s.array(&js_records.iter(&s).collect::<Vec<_>>()) else { return };
    if let Err(e) = cb.call(None, &[arr.value()]) {
        s.report_exception(&e);
    }
}

const MODULE: &str = "lpOriginPrivateFileSystem";
/// The hidden slot of a `File` made by `getFile()` that holds its entry.
const BACKING: &str = "lpOpfsBacking";

struct Entry;
impl JsClass for Entry {
    const NAME: &'static str = "OpfsEntry";
    type Data = Handle;
    type Parent = NoParent;

    fn define(def: &mut ClassDef<Self>) {
        def.not_exposed();
    }
}

struct Access;
impl JsClass for Access {
    const NAME: &'static str = "OpfsAccess";
    type Data = RefCell<Lease>;
    type Parent = NoParent;

    fn define(def: &mut ClassDef<Self>) {
        def.not_exposed();
    }
}

pub(crate) fn register(engine: &Engine) {
    engine.register::<Entry>();
    engine.register::<Access>();
}

fn invalid_handle() -> JsError {
    JsError::Type("Expected a file system handle.".into())
}

fn entry<'s>(s: &Scope<'s>, a: &Args<'s>, index: usize) -> JsResult<&'s Handle> {
    s.unwrap_arg::<Entry>(a, index).ok_or_else(invalid_handle)
}

fn access<'s>(s: &Scope<'s>, a: &Args<'s>) -> JsResult<&'s RefCell<Lease>> {
    s.unwrap_arg::<Access>(a, 0).ok_or_else(|| JsError::Type("Expected an open file access handle.".into()))
}

fn js_error(error: Error) -> JsError {
    match error {
        Error::InvalidName => JsError::Type(error.to_string().into()),
        _ => JsError::dom(error.name(), error.to_string()),
    }
}

fn unsigned(value: Value<'_>) -> JsResult<u64> {
    let invalid = || JsError::Type("File offset is outside the unsigned 64-bit range.".into());
    // Web IDL unsigned long long conversion can produce integers that cannot
    // be represented exactly by a JS number. The wrappers pass decimal text
    // for those, and numbers for ordinary offsets and view lengths.
    if value.is_string() {
        return value.to_string()?.parse().map_err(|_| invalid());
    }
    let n = value.to_number()?;
    if n.fract() == 0.0 && (0.0..18_446_744_073_709_551_616.0).contains(&n) { Ok(n as u64) } else { Err(invalid()) }
}

fn offset(value: Value<'_>) -> JsResult<Option<u64>> {
    if value.is_null() { Ok(None) } else { unsigned(value).map(Some) }
}

/// Queue work on the document or worker event loop. It runs after the
/// current microtask checkpoint. Dropping a discarded task also drops its
/// work, releasing any file mutation reservation it owns.
fn queue_storage_task<'s>(s: &Scope<'s>, work: impl FnOnce() -> JsResult<()> + 'static) -> JsResult<Value<'s>> {
    let page = crate::target::page_of(s)?;
    let owner = Rc::downgrade(&page);
    let realm = s.realm().downgrade();
    let deferred = s.deferred()?;
    let promise = deferred.promise.get(s);
    page.post_task(Box::new(move || {
        let Some(realm) = realm.upgrade() else { return };
        let Ok(scope) = realm.scope() else { return };
        let result = if !realm.is_disposed() && owner.upgrade().is_some_and(|page| !page.is_disposed() && !page.is_detached()) {
            work()
        } else {
            drop(work);
            Err(JsError::dom("AbortError", "The file system operation's context has closed."))
        };
        let settled = match result {
            Ok(()) => deferred.resolve(&scope, scope.undefined()),
            Err(error) => deferred.reject(&scope, error.to_value(&scope)),
        };
        if let Err(error) = settled { scope.report_exception(&error); }
    }));
    Ok(promise)
}

fn queue_mutation<'s>(s: &Scope<'s>, mutation: Mutation) -> JsResult<Value<'s>> {
    queue_storage_task(s, move || mutation.commit().map_err(js_error))
}

fn wrap_entry<'s>(s: &Scope<'s>, handle: Handle) -> JsResult<Value<'s>> {
    Ok(s.wrap::<Entry>(handle, None)?.value())
}

/// The locator of a FileSystemFileHandle or FileSystemDirectoryHandle, or
/// `None` for any other value (the serialization steps of `FileSystemHandle`).
pub(crate) fn handle_of(s: &Scope<'_>, value: Value<'_>) -> Option<Handle> {
    s.unwrap::<Entry>(value).map(|handle| (*handle).clone())
}

/// The deserialization steps of `FileSystemHandle`: a new handle of the same
/// entry in `s`'s realm. Only a secure context of the handle's own origin
/// receives it (a cross-origin, opaque-origin or insecure receiver gets a
/// DataCloneError, which message delivery turns into `messageerror`).
pub(crate) fn clone_handle<'s>(s: &Scope<'s>, handle: &Handle) -> JsResult<Value<'s>> {
    let page = crate::target::page_of(s)?;
    let receiver = crate::storage::tuple_origin(s, &page).map(|origin| crate::storage::partitioned_key(&page, &origin));
    if !crate::secure_context::secure(s, &page) || receiver.as_deref() != Some(handle.origin()) {
        return Err(JsError::dom("DataCloneError", "The file system handle cannot be cloned into this context."));
    }
    // The same storage partition too: a credentialless frame's file system is not the normal one's, though
    // their origins are equal.
    let (namespace, buckets) = {
        let storage = page.local_storage.borrow();
        (storage.opfs(), storage.buckets())
    };
    if !handle.in_partition(&namespace, &buckets) {
        return Err(JsError::dom("DataCloneError", "The file system handle cannot be cloned into this context."));
    }
    let dedicated = s.global_data::<crate::worker_scope::DedicatedWorkerGlobalScope>().is_some();
    let wrap = module(s, &page, dedicated)?.get_atom("wrapEntry")?.as_object().ok_or_else(invalid_handle)?;
    let entry = wrap_entry(s, handle.clone())?;
    wrap.call(None, &[entry])
}

/// Wrap a named bucket's root through this realm's ordinary OPFS interface
/// module so default and named handles share constructors and prototypes.
pub(crate) fn bucket_directory<'s>(
    s: &Scope<'s>,
    page: &Rc<PageDom>,
    bucket: &crate::storage_buckets::catalog::Bucket,
) -> JsResult<Value<'s>> {
    bucket.lease.check().map_err(|_| JsError::dom("InvalidStateError", "The storage bucket no longer exists."))?;
    let dedicated = s.global_data::<crate::worker_scope::DedicatedWorkerGlobalScope>().is_some();
    let wrap = module(s, page, dedicated)?.get_atom("wrapEntry")?.as_object().ok_or_else(invalid_handle)?;
    let root = wrap_entry(s, bucket.opfs.root(&bucket.origin))?;
    wrap.call(None, &[root])
}

/// `StorageAccessHandle.getDirectory()`: the root of the document's origin in its unpartitioned
/// storage key (the first-party one), wrapped like `navigator.storage.getDirectory()`'s.
pub(crate) fn handle_directory<'s>(s: &Scope<'s>, page: &Rc<PageDom>) -> JsResult<Value<'s>> {
    let origin = crate::storage::tuple_origin(s, page)
        .ok_or_else(|| JsError::dom("SecurityError", "Storage is unavailable for an opaque origin."))?;
    let dedicated = s.global_data::<crate::worker_scope::DedicatedWorkerGlobalScope>().is_some();
    let wrap = module(s, page, dedicated)?.get_atom("wrapEntry")?.as_object().ok_or_else(invalid_handle)?;
    let root = wrap_entry(s, page.local_storage.borrow().opfs().root(&origin))?;
    wrap.call(None, &[root])
}

fn natives<'s>(s: &Scope<'s>, page: &PageDom) -> JsResult<Object<'s>> {
    let native = s.object();
    native.set_prototype(s.null());
    native.set_atom("writableSlot", crate::streams::shared_slot(s, page, "FileSystemWritableFileStream")?)?;
    macro_rules! operation {
        ($name:literal, $f:expr) => {
            native.set_atom($name, s.function($name, $f)?.value())?
        };
    }
    operation!("storageTask", |s, _, _| queue_storage_task(s, || Ok(())));
    operation!("root", |s, _, _| {
        let page = crate::target::page_of(s)?;
        let origin = crate::storage::storage_origin(s, &page)?;
        let storage = page.local_storage.borrow().opfs();
        wrap_entry(s, storage.root(&origin))
    });
    operation!("entry", |s, _, a| Ok(if s.unwrap_arg::<Entry>(&a, 0).is_some() { a.get(0) } else { s.null() }));
    operation!("kind", |s, _, a| Ok(s.string(match entry(s, &a, 0)?.kind() {
        Kind::Directory => "directory",
        Kind::File => "file",
    })));
    operation!("name", |s, _, a| Ok(s.string(&entry(s, &a, 0)?.name())));
    operation!("id", |s, _, a| Ok(s.string(&entry(s, &a, 0)?.unique_id().map_err(js_error)?)));
    operation!("same", |s, _, a| Ok(s.boolean(entry(s, &a, 0)?.is_same_entry(entry(s, &a, 1)?))));
    operation!("find", |s, _, a| {
        let dir = entry(s, &a, 0)?;
        let name = a.get(1).to_string()?;
        let kind = match a.get(2).to_string()?.as_str() {
            "directory" => Kind::Directory,
            "file" => Kind::File,
            _ => return Err(invalid_handle()),
        };
        wrap_entry(s, dir.get(&name, kind, a.get(3).to_bool()).map_err(js_error)?)
    });
    operation!("next", |s, _, a| {
        let after = if a.get(1).is_null() { None } else { Some(a.get(1).to_string()?) };
        match entry(s, &a, 0)?.next(after.as_deref()).map_err(js_error)? {
            None => Ok(s.null()),
            Some((name, child)) => Ok(s.array(&[s.string(&name), wrap_entry(s, child)?])?.value()),
        }
    });
    operation!("resolve", |s, _, a| {
        let Some(names) = entry(s, &a, 0)?.resolve(entry(s, &a, 1)?).map_err(js_error)? else { return Ok(s.null()) };
        let mut path = RootedVec::new();
        for name in names {
            path.push(s, s.string(&name));
        }
        Ok(s.array(&path.iter(s).collect::<Vec<_>>())?.value())
    });
    operation!("remove", |s, _, a| {
        let mutation = entry(s, &a, 0)?.reserve_remove(a.get(1).to_bool()).map_err(js_error)?;
        queue_mutation(s, mutation)
    });
    operation!("removeEntry", |s, _, a| {
        let mutation = entry(s, &a, 0)?.reserve_remove_entry(&a.get(1).to_string()?, a.get(2).to_bool()).map_err(js_error)?;
        queue_mutation(s, mutation)
    });
    operation!("move", |s, _, a| {
        let to = if a.get(1).is_null() { None } else { Some(entry(s, &a, 1)?) };
        let name = if a.get(2).is_null() { None } else { Some(a.get(2).to_string()?) };
        let mutation = entry(s, &a, 0)?.reserve_move(to, name.as_deref()).map_err(js_error)?;
        queue_mutation(s, mutation)
    });
    operation!("snapshot", |s, _, a| {
        let file = entry(s, &a, 0)?;
        let (bytes, mtime) = file.snapshot().map_err(js_error)?;
        let name = file.name();
        let content_type = pyro_net::static_files::content_type(Path::new(&name));
        let mime = match content_type.split(';').next().unwrap_or("") {
            "application/octet-stream" => "",
            mime => mime,
        };
        let blob = s.wrap::<File>(BlobData { bytes: bytes.into(), mime: mime.into(), file: Some((name, mtime as f64)) }, None)?;
        // The File remembers the entry it came from, so a later read can tell that the entry is gone.
        s.set_hidden(blob, BACKING, a.get(0))?;
        Ok(blob.value())
    });
    // FS "write a chunk" reads a Blob chunk's bytes; a File of an OPFS entry that was removed since
    // `getFile()` has no bytes to read any more (Chrome: NotFoundError). Any other Blob passes.
    operation!("checkBacking", |s, _, a| {
        let Some(blob) = a.get(0).as_object() else { return Ok(s.undefined()) };
        if let Some(backing) = s.get_hidden(blob, BACKING)? {
            if let Some(handle) = s.unwrap::<Entry>(backing) {
                handle.file_exists().map_err(js_error)?;
            }
        }
        Ok(s.undefined())
    });
    operation!("openWritable", |s, _, a| {
        let exclusive = match a.get(2).to_string()?.as_str() {
            "siloed" => false,
            "exclusive" => true,
            _ => return Err(JsError::Type("Unknown writable file stream mode.".into())),
        };
        let owner = crate::target::page_of(s)?.bfcache_owner();
        let lease = entry(s, &a, 0)?.writable_with_owner(a.get(1).to_bool(), exclusive, owner).map_err(js_error)?;
        Ok(s.wrap::<Access>(RefCell::new(lease), None)?.value())
    });
    operation!("openSync", |s, _, a| {
        let mode = match a.get(1).to_string()?.as_str() {
            "read-only" => Mode::ReadOnly,
            "readwrite" => Mode::ReadWrite,
            "readwrite-unsafe" => Mode::ReadWriteUnsafe,
            _ => return Err(JsError::Type("Unknown synchronous file access mode.".into())),
        };
        let owner = crate::target::page_of(s)?.bfcache_owner();
        let lease = entry(s, &a, 0)?.sync_with_owner(mode, owner).map_err(js_error)?;
        Ok(s.wrap::<Access>(RefCell::new(lease), None)?.value())
    });
    operation!("write", |s, _, a| {
        let data = crate::encoding::buffer_source_bytes(s, a.get(1))?
            .ok_or_else(|| JsError::Type("Expected file bytes.".into()))?;
        let at = offset(a.get(2))?;
        let written = access(s, &a)?.borrow_mut().write(&data, at).map_err(js_error)?;
        Ok(s.number(written as f64))
    });
    operation!("read", |s, _, a| {
        let len =
            usize::try_from(unsigned(a.get(1))?).map_err(|_| JsError::Type("Buffer size is too large.".into()))?;
        let at = offset(a.get(2))?;
        let data = access(s, &a)?.borrow_mut().read_bytes(len, at).map_err(js_error)?;
        crate::encoding::uint8_array(s, &data)
    });
    operation!("seek", |s, _, a| {
        let position = unsigned(a.get(1))?;
        access(s, &a)?.borrow_mut().seek(position).map_err(js_error)?;
        Ok(s.undefined())
    });
    operation!("truncate", |s, _, a| {
        let size = unsigned(a.get(1))?;
        access(s, &a)?.borrow_mut().truncate(size).map_err(js_error)?;
        Ok(s.undefined())
    });
    operation!("size", |s, _, a| {
        let size = access(s, &a)?.borrow_mut().size().map_err(js_error)?;
        Ok(s.number(size as f64))
    });
    operation!("flush", |s, _, a| {
        access(s, &a)?.borrow_mut().flush().map_err(js_error)?;
        Ok(s.undefined())
    });
    operation!("close", |s, _, a| {
        access(s, &a)?.borrow_mut().close().map_err(js_error)?;
        Ok(s.undefined())
    });
    operation!("abort", |s, _, a| {
        access(s, &a)?.borrow_mut().abort().map_err(js_error)?;
        Ok(s.undefined())
    });
    operation!("createObserver", |s, _, a| {
        let page = crate::target::page_of(s)?;
        let cb = a.get(0).as_object().ok_or_else(|| JsError::Type("Expected a callback function.".into()))?;
        let wrap = a.get(1).as_object().ok_or_else(invalid_handle)?;
        let id = NEXT_OBSERVER_ID.fetch_add(1, Ordering::Relaxed);
        OBSERVERS.with(|m| {
            m.borrow_mut().insert(
                id,
                ObserverSlot {
                    realm: s.realm().downgrade(),
                    page: Rc::downgrade(&page),
                    callback: Persistent::new(s, cb.value()),
                    wrap: Persistent::new(s, wrap.value()),
                },
            );
        });
        Ok(s.number(id as f64))
    });
    operation!("observe", |s, _, a| {
        let page = crate::target::page_of(s)?;
        let id = unsigned(a.get(0))?;
        let target = entry(s, &a, 1)?;
        let recursive = a.get(2).to_bool();
        let poster = page.remote_poster();
        let notify: store::ObserverCallback = Arc::new(move |records| {
            if let Some(poster) = &poster {
                let poster2 = poster.clone();
                poster(Box::new(move || {
                    poster2(Box::new(move || deliver_observer_records(id, records)));
                }));
            }
        });
        target.observe(id, recursive, notify).map_err(js_error)?;
        Ok(s.undefined())
    });
    operation!("unobserve", |s, _, a| {
        let id = unsigned(a.get(0))?;
        let target = entry(s, &a, 1)?;
        target.unobserve(id);
        Ok(s.undefined())
    });
    operation!("disconnectObserver", |s, _, a| {
        let id = unsigned(a.get(0))?;
        if let Some(arr) = a.get(1).as_object() {
            let len = arr.get_atom("length")?.to_number().unwrap_or(0.0) as u32;
            for i in 0..len {
                if let Ok(v) = arr.get_index(i) {
                    if let Some(h) = s.unwrap::<Entry>(v) {
                        h.disconnect_observer(id);
                    }
                }
            }
        }
        OBSERVERS.with(|m| { m.borrow_mut().remove(&id); });
        Ok(s.undefined())
    });
    operation!("nextTask", |s, _, a| {
        let page = crate::target::page_of(s)?;
        let Some(cb) = a.get(0).as_object() else { return Ok(s.undefined()) };
        let realm = s.realm().downgrade();
        let cb = Persistent::new(s, cb.value());
        let weak = Rc::downgrade(&page);
        page.post_task(Box::new(move || {
            let Some(page) = weak.upgrade().filter(|p| !p.is_disposed()) else { return };
            let Some(realm) = realm.upgrade() else { return };
            let Ok(s) = realm.scope() else { return };
            if let Some(f) = cb.get(&s).as_object() {
                if let Err(e) = f.call(None, &[]) {
                    s.report_exception(&e);
                }
            }
            let _ = page;
        }));
        Ok(s.undefined())
    });
    Ok(native)
}

pub(crate) fn module<'s>(s: &Scope<'s>, page: &Rc<PageDom>, dedicated: bool) -> JsResult<Object<'s>> {
    let holder = crate::worker_scope::module_holder(s, page)?;
    if let Some(module) = s.get_hidden(holder, MODULE)?.and_then(|v| v.as_object()) {
        return Ok(module);
    }
    let native = Persistent::new(s, natives(s, page)?.value());
    let streams = s.eval(include_str!("streams.js"), Some("pyro://internal/opfs-streams.js"), 1)?;
    let streams = streams.as_object().ok_or_else(invalid_handle)?.call(None, &[native.get(s)])?;
    let streams = Persistent::new(s, streams);
    let factory = s.eval(include_str!("handles.js"), Some("pyro://internal/opfs-handles.js"), 1)?;
    let module = factory
        .as_object()
        .ok_or_else(invalid_handle)?
        .call(None, &[native.get(s), streams.get(s), s.boolean(dedicated)])?;
    s.set_hidden(holder, MODULE, module)?;
    module.as_object().ok_or_else(invalid_handle)
}
