//! WebMCP Imperative API (https://webmachinelearning.github.io/webmcp/): `document.modelContext`,
//! `ModelContext`, `Tool`, `ToolActivatedEvent`, `ToolCancelEvent`, lazily loaded in JS (`webmcp.js`)
//! on a realm's first use and restricted to secure contexts.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use pyro_dom::NodeId;
use pyro_js::{ClassDef, JsClass, JsError, JsResult, Object, Persistent, Scope, Value, WeakRealm};
use rustc_hash::FxHashMap;

use crate::lazy_module::LazyModule;
use crate::node::NodeData;
use crate::page::PageDom;

static MODULE: LazyModule = LazyModule {
    key: "lpWebMcp",
    source: include_str!("webmcp.js"),
    url: "pyro://internal/webmcp.js",
    natives: Some(natives),
};

struct PendingExecution {
    caller_page_id: u64,
    target_page_id: u64,
    caller_page: Weak<PageDom>,
    target_page: Weak<PageDom>,
    tool_name: String,
    caller_realm: WeakRealm,
    completion_cb: Persistent,
    aborted: bool,
}

struct FormExecState {
    page: Weak<PageDom>,
    form: NodeId,
    submitter: Option<NodeId>,
    autosubmit: bool,
    submitting: bool,
    responded: bool,
    js_submitted: bool,
    ignored_unrelated: bool,
}

thread_local! {
    static NEXT_UUID: Cell<u64> = const { Cell::new(1) };
    static PENDING_EXECUTIONS: RefCell<FxHashMap<u64, PendingExecution>> = RefCell::new(FxHashMap::default());
    static PAGES_BY_ID: RefCell<FxHashMap<u64, Weak<PageDom>>> = RefCell::new(FxHashMap::default());
    static ACTIVE_FORM_TOOLS: RefCell<FxHashMap<(u64, NodeId), u64>> = RefCell::new(FxHashMap::default());
    static FORM_EXEC_STATES: RefCell<FxHashMap<u64, FormExecState>> = RefCell::new(FxHashMap::default());
    static DECLARATIVE_SYNC_QUEUED: RefCell<rustc_hash::FxHashSet<u64>> = RefCell::new(rustc_hash::FxHashSet::default());
    static DIRTY_DECL_FORMS: RefCell<FxHashMap<u64, Vec<NodeId>>> = RefCell::new(FxHashMap::default());
    static TOOL_LOOKUPS: RefCell<FxHashMap<u64, (WeakRealm, Persistent)>> = RefCell::new(FxHashMap::default());
}

fn remember_page(page: &Rc<PageDom>) {
    let id = page.id();
    PAGES_BY_ID.with(|map| {
        let mut map = map.borrow_mut();
        if map.len() > 256 {
            map.retain(|_, w| w.strong_count() > 0);
        }
        map.insert(id, Rc::downgrade(page));
    });
}

fn page_by_id(id: u64) -> Option<Rc<PageDom>> {
    PAGES_BY_ID.with(|map| map.borrow().get(&id).and_then(Weak::upgrade))
}

/// `ModelContext`, `Tool`, `ToolActivatedEvent`, `ToolCancelEvent` on a window global
/// (`[SecureContext]`: absent elsewhere).
pub(crate) fn define_globals<W: JsClass>(def: &mut ClassDef<W>)
where
    W::Data: crate::window::WindowHost,
{
    macro_rules! interface {
        ($($name:literal),+) => {$(
            def.global_value_accessor(
                $name,
                |s, w| {
                    let page = crate::window::WindowHost::page(w);
                    if !crate::secure_context::secure(s, page) {
                        return Ok(s.undefined());
                    }
                    MODULE.global(s, page, $name)
                },
                |s, w, value| crate::lazy_module::replace(s, crate::window::WindowHost::page(w), $name, value),
            );
        )+};
    }
    interface!("ModelContext", "Tool", "ToolActivatedEvent", "ToolCancelEvent");
}

/// `[SecureContext, SameObject] readonly attribute ModelContext modelContext` on `Document`.
pub(crate) fn model_context<'s>(s: &Scope<'s>, this: Object<'s>, n: &NodeData) -> JsResult<Value<'s>> {
    let page = n.page();
    if !crate::secure_context::secure(s, page) {
        return Ok(s.undefined());
    }
    if let Some(mc) = s.get_hidden(this, "lpModelContext")? {
        return Ok(mc);
    }
    remember_page(page);
    let mc = if let Some(realm) = page.main_world_realm() {
        if realm.id() == s.realm_id() {
            MODULE.helper(s, page, "createModelContext", &[this.value()])?
        } else {
            let ts = realm.scope()?;
            let doc_in_ts = Persistent::new(s, this.value()).get(&ts);
            let mc_in_ts = MODULE.helper(&ts, page, "createModelContext", &[doc_in_ts])?;
            Persistent::new(&ts, mc_in_ts).get(s)
        }
    } else {
        MODULE.helper(s, page, "createModelContext", &[this.value()])?
    };
    s.set_hidden(this, "lpModelContext", mc)?;
    Ok(mc)
}

/// Unloading document cleanup steps (called from `PageDom::detach` and `PageDom::dispose`).
pub(crate) fn release_document(page: &PageDom) {
    let has_pending = PENDING_EXECUTIONS.with(|m| !m.borrow().is_empty());
    if !has_pending {
        return;
    }
    let id = page.id();
    let to_clean: Vec<u64> = PENDING_EXECUTIONS.with(|m| {
        m.borrow()
            .iter()
            .filter(|(_, ex)| ex.caller_page_id == id || ex.target_page_id == id)
            .map(|(uuid, _)| *uuid)
            .collect()
    });
    for uuid in to_clean {
        let Some(ex) = PENDING_EXECUTIONS.with(|m| m.borrow_mut().remove(&uuid)) else {
            continue;
        };
        if ex.target_page_id == id && ex.caller_page_id != id {
            // Target document unloaded: reject caller's promise with AbortError.
            let Some(caller_page) = ex.caller_page.upgrade() else { continue };
            if caller_page.is_disposed() {
                continue;
            }
            let realm = ex.caller_realm;
            let cb = ex.completion_cb;
            let caller_clone = Rc::clone(&caller_page);
            caller_page.post_task(Box::new(move || {
                if caller_clone.is_disposed() {
                    return;
                }
                let Some(realm) = realm.upgrade() else { return };
                let Ok(s) = realm.scope() else { return };
                if let Some(f) = cb.get(&s).as_object() {
                    let _ = f.call(None, &[s.null(), s.string("AbortError")]);
                }
            }));
        } else if ex.caller_page_id == id && ex.target_page_id != id {
            // Caller document unloaded: cancel pending execution on target document.
            let Some(target_page) = ex.target_page.upgrade() else { continue };
            if target_page.is_disposed() {
                continue;
            }
            let tool_name = ex.tool_name;
            let target_clone = Rc::clone(&target_page);
            target_page.post_task(Box::new(move || {
                cancel_on_target(&target_clone, uuid, &tool_name);
            }));
        }
    }
}

fn cancel_on_target(target_page: &Rc<PageDom>, uuid: u64, tool_name: &str) {
    if target_page.is_disposed() {
        return;
    }
    let Some(realm) = target_page.main_world_realm() else { return };
    let Ok(ts) = realm.scope() else { return };
    let Ok(Some(module)) = MODULE.existing(&ts, target_page) else { return };
    let Ok(doc_obj) = crate::node::wrap_node(&ts, target_page, target_page.document()) else { return };
    let Ok(Some(mc)) = ts.get_hidden(doc_obj, "lpModelContext") else { return };
    if let Ok(Some(f)) = module.get("_cancelExecution").map(|v| v.as_object()) {
        let _ = f.call(None, &[mc, ts.number(uuid as f64), ts.string(tool_name)]);
    }
}

fn doc_of(s: &Scope<'_>, val: Value<'_>) -> Option<(Rc<PageDom>, NodeId)> {
    // SAFETY: only `page` (Rc) and `id` (Copy) are read synchronously before any GC.
    let data = unsafe { s.unwrap_rooted::<crate::node::Node>(val) }?;
    Some((Rc::clone(data.page()), data.id))
}

fn is_doc_active(page: &PageDom, doc_id: NodeId) -> bool {
    doc_id == page.document() && page.is_fully_active()
}

fn serialized_origin(page: &PageDom) -> String {
    if page.has_opaque_origin() {
        return "null".to_string();
    }
    crate::storage::document_origin(page).unwrap_or_else(|| "null".to_string())
}

fn is_opaque_origin(page: &PageDom) -> bool {
    page.has_opaque_origin() || crate::storage::document_origin(page).is_none()
}

fn parse_trustworthy_origin(input: &str) -> Option<String> {
    let url = pyro_net::Url::parse(input).ok()?;
    if !pyro_net::is_potentially_trustworthy_url(&url) {
        return None;
    }
    let origin = url.origin();
    if !matches!(origin, url::Origin::Tuple(..)) {
        return None;
    }
    Some(origin.ascii_serialization())
}

fn traversable_pages(page: &Rc<PageDom>) -> Vec<Rc<PageDom>> {
    let mut out = vec![Rc::clone(page)];
    if let Some(hooks) = page.hooks() {
        for other in hooks.frame_tree() {
            if other.id() != page.id() {
                out.push(other);
            }
        }
    }
    out
}

fn existing_mc<'s>(s: &Scope<'s>, page: &Rc<PageDom>) -> Option<Value<'s>> {
    let doc_obj = crate::node::wrap_node(s, page, page.document()).ok()?;
    s.get_hidden(doc_obj, "lpModelContext").ok().flatten()
}

fn ensure_mc<'s>(s: &Scope<'s>, page: &Rc<PageDom>) -> Option<Value<'s>> {
    let doc_obj = crate::node::wrap_node(s, page, page.document()).ok()?;
    let val = doc_obj.value();
    let obj = val.as_object()?;
    if let Ok(Some(mc)) = s.get_hidden(obj, "lpModelContext") {
        return Some(mc);
    }
    remember_page(page);
    let mc = MODULE.helper(s, page, "createModelContext", &[val]).ok()?;
    let _ = s.set_hidden(obj, "lpModelContext", mc);
    Some(mc)
}

/// Syncs declarative `<form toolname=...>` tools on `page`, creating `ModelContext` if needed.
fn sync_declarative_for_page(page: &Rc<PageDom>) {
    if page.is_disposed() || !page.is_fully_active() {
        return;
    }
    let Some(realm) = page.main_world_realm() else { return };
    let Ok(ts) = realm.scope() else { return };
    let Some(mc) = (if page.dom.borrow().tool_forms_seen {
        ensure_mc(&ts, page)
    } else {
        existing_mc(&ts, page)
    }) else {
        return;
    };
    let dirty_nodes = DIRTY_DECL_FORMS.with(|m| m.borrow_mut().remove(&page.id())).unwrap_or_default();
    let Ok(Some(module)) = MODULE.existing(&ts, page) else { return };
    if !dirty_nodes.is_empty() {
        if let Ok(Some(clear_fn)) = module.get("_clearRejectedForm").map(|v| v.as_object()) {
            for node in dirty_nodes {
                if let Ok(obj) = crate::node::wrap_node(&ts, page, node) {
                    let _ = clear_fn.call(None, &[mc, obj.value()]);
                }
            }
        }
    }
    if let Ok(Some(f)) = module.get("_syncDeclarativeTools").map(|v| v.as_object()) {
        let _ = f.call(None, &[mc]);
    }
}

/// Notes that `node` (or an ancestor `<form>`) changed in a WebMCP-relevant way and schedules sync.
pub(crate) fn note_declarative_dirty(page: &Rc<PageDom>, node: NodeId) {
    if page.is_disposed() || !page.is_fully_active() {
        return;
    }
    let dirty_form = {
        let dom = page.dom.borrow();
        let mut cur = Some(node);
        let mut found = node;
        while let Some(id) = cur {
            if let Ok(el) = dom.element(id) {
                if el.is_html() && &*el.name.local == "form" {
                    found = id;
                    break;
                }
            }
            cur = dom.parent(id).ok().flatten();
        }
        found
    };
    DIRTY_DECL_FORMS.with(|m| {
        m.borrow_mut().entry(page.id()).or_default().push(dirty_form);
    });
    schedule_declarative_sync(page);
}

/// Schedules a coalesced task on `page` to scan and sync declarative `<form toolname=...>` tools.
pub(crate) fn schedule_declarative_sync(page: &Rc<PageDom>) {
    if page.is_disposed() || !page.is_fully_active() {
        return;
    }
    remember_page(page);
    let id = page.id();
    let inserted = DECLARATIVE_SYNC_QUEUED.with(|set| set.borrow_mut().insert(id));
    if !inserted {
        return;
    }
    let weak = Rc::downgrade(page);
    page.post_task(Box::new(move || {
        DECLARATIVE_SYNC_QUEUED.with(|set| {
            set.borrow_mut().remove(&id);
        });
        let Some(page) = weak.upgrade() else { return };
        sync_declarative_for_page(&page);
    }));
}

fn clear_form_exec(uuid: u64) {
    let Some(st) = FORM_EXEC_STATES.with(|m| m.borrow_mut().remove(&uuid)) else {
        return;
    };
    if let Some(page) = st.page.upgrade() {
        ACTIVE_FORM_TOOLS.with(|m| {
            if m.borrow().get(&(page.id(), st.form)) == Some(&uuid) {
                m.borrow_mut().remove(&(page.id(), st.form));
            }
        });
        if !page.is_disposed() {
            page.dom.borrow_mut().set_tool_active(st.form, st.submitter, false);
        }
    }
}

/// Cancels an active pre-submission declarative execution when its `<form>` is removed or mutated.
pub(crate) fn on_declarative_form_removed(page: &Rc<PageDom>, form: NodeId) {
    let page_id = page.id();
    let Some(uuid) = ACTIVE_FORM_TOOLS.with(|m| m.borrow().get(&(page_id, form)).copied()) else {
        return;
    };
    let in_flight_submit = FORM_EXEC_STATES.with(|m| {
        m.borrow()
            .get(&uuid)
            .is_some_and(|st| st.submitting || st.responded)
    });
    if in_flight_submit {
        return;
    }
    ACTIVE_FORM_TOOLS.with(|m| m.borrow_mut().remove(&(page_id, form)));
    if let Some(st) = FORM_EXEC_STATES.with(|m| m.borrow_mut().remove(&uuid)) {
        if !page.is_disposed() {
            page.dom.borrow_mut().set_tool_active(st.form, st.submitter, false);
        }
    }
    let tool_name = PENDING_EXECUTIONS
        .with(|m| m.borrow().get(&uuid).map(|ex| ex.tool_name.clone()))
        .unwrap_or_default();
    let page_clone = Rc::clone(page);
    page.post_task(Box::new(move || {
        cancel_on_target(&page_clone, uuid, &tool_name);
    }));
    complete_execution(uuid, None, Some("AbortError"));
}

/// Cancels an active pre-submission declarative execution when `form.reset()` runs.
pub(crate) fn on_form_reset(page: &Rc<PageDom>, form: NodeId) {
    on_declarative_form_removed(page, form);
}

/// Marks a declarative tool execution when `submit` is dispatched on `form`.
pub(crate) fn on_submit_begin(_page: &PageDom, form: NodeId, submitter: Option<NodeId>) -> Option<u64> {
    let page_id = _page.id();
    let uuid = ACTIVE_FORM_TOOLS.with(|m| m.borrow().get(&(page_id, form)).copied())?;
    FORM_EXEC_STATES.with(|m| {
        if let Some(st) = m.borrow_mut().get_mut(&uuid) {
            st.responded = false;
            st.js_submitted = false;
            st.ignored_unrelated = !st.autosubmit && submitter != st.submitter;
            if !st.ignored_unrelated {
                st.submitting = true;
            }
        }
    });
    Some(uuid)
}

/// Records that `form.submit()` was invoked inside the active `submit` handler.
pub(crate) fn on_js_form_submit(page: &PageDom, form: NodeId) {
    let page_id = page.id();
    if let Some(uuid) = ACTIVE_FORM_TOOLS.with(|m| m.borrow().get(&(page_id, form)).copied()) {
        FORM_EXEC_STATES.with(|m| {
            if let Some(st) = m.borrow_mut().get_mut(&uuid) {
                st.js_submitted = true;
            }
        });
    }
}

/// Handles `SubmitEvent.respondWith(value)` on an active declarative execution.
pub(crate) fn declarative_respond_with<'s>(
    s: &Scope<'s>,
    page: &Rc<PageDom>,
    uuid: u64,
    value: Value<'s>,
) -> JsResult<()> {
    let ignored = FORM_EXEC_STATES.with(|m| {
        if let Some(st) = m.borrow_mut().get_mut(&uuid) {
            if st.ignored_unrelated {
                return true;
            }
            st.responded = true;
        }
        false
    });
    if ignored {
        return Ok(());
    }
    let Some(mc) = existing_mc(s, page) else {
        return Ok(());
    };
    let _ = MODULE.helper(s, page, "_handleRespondWith", &[mc, s.number(uuid as f64), value])?;
    Ok(())
}

/// Finishes `submit` dispatch on a declarative tool form.
pub(crate) fn on_submit_end(_page: &Rc<PageDom>, _form: NodeId, uuid: u64, proceed: bool, responded: bool) {
    let (js_submitted, ignored_unrelated) = FORM_EXEC_STATES
        .with(|m| m.borrow().get(&uuid).map_or((false, false), |st| (st.js_submitted, st.ignored_unrelated)));
    if ignored_unrelated {
        return;
    }
    clear_form_exec(uuid);
    if responded {
        return;
    }
    if proceed || js_submitted {
        complete_execution(uuid, None, None);
    } else {
        complete_execution(uuid, None, Some("OperationError"));
    }
}

fn string_array(val: Value<'_>) -> Vec<String> {
    let Some(obj) = val.as_object() else { return Vec::new() };
    let Ok(len_val) = obj.get_atom("length") else { return Vec::new() };
    let len = len_val.to_number().unwrap_or(0.0).max(0.0) as usize;
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        if let Ok(item) = obj.get(&i.to_string()) {
            if let Some(s) = item.as_string() {
                out.push(s.to_owned());
            }
        }
    }
    out
}

fn tool_exposed_to(owner_origin: &str, owner_opaque: bool, exposed: &[String], accessing_origin: &str, accessing_opaque: bool) -> bool {
    if !owner_opaque && !accessing_opaque && owner_origin == accessing_origin {
        return true;
    }
    if accessing_opaque {
        return false;
    }
    exposed.iter().any(|o| o == accessing_origin)
}

fn natives<'s>(s: &Scope<'s>) -> JsResult<Object<'s>> {
    let native = s.object();

    native.set_atom(
        "isActive",
        s.function("isActive", |s, _, a| {
            let active = doc_of(s, a.get(0)).is_some_and(|(p, id)| is_doc_active(&p, id));
            Ok(s.boolean(active))
        })?
        .value(),
    )?;

    native.set_atom(
        "isAllowed",
        s.function("isAllowed", |s, _, a| {
            let allowed = doc_of(s, a.get(0))
                .is_some_and(|(p, _)| crate::permissions_policy::check_feature(s, &p, "tools"));
            Ok(s.boolean(allowed))
        })?
        .value(),
    )?;

    native.set_atom(
        "originOf",
        s.function("originOf", |s, _, a| {
            let origin = doc_of(s, a.get(0)).map_or_else(|| "null".to_string(), |(p, _)| serialized_origin(&p));
            Ok(s.string(&origin))
        })?
        .value(),
    )?;

    native.set_atom(
        "isOpaqueOrigin",
        s.function("isOpaqueOrigin", |s, _, a| {
            let opaque = doc_of(s, a.get(0)).is_none_or(|(p, _)| is_opaque_origin(&p));
            Ok(s.boolean(opaque))
        })?
        .value(),
    )?;

    native.set_atom(
        "parseTrustworthyOrigin",
        s.function("parseTrustworthyOrigin", |s, _, a| {
            let Some(raw) = a.get(0).as_string() else { return Ok(s.null()) };
            match parse_trustworthy_origin(&raw) {
                Some(origin) => Ok(s.string(&origin)),
                None => Ok(s.null()),
            }
        })?
        .value(),
    )?;

    native.set_atom(
        "pageIdOf",
        s.function("pageIdOf", |s, _, a| {
            let id = doc_of(s, a.get(0)).map_or(0, |(p, _)| p.id());
            Ok(s.number(id as f64))
        })?
        .value(),
    )?;

    native.set_atom(
        "setToolLookup",
        s.function("setToolLookup", |s, _, a| {
            if let Ok(page) = crate::target::page_of(s) {
                let cb = Persistent::new(s, a.get(0));
                let realm = s.realm().downgrade();
                TOOL_LOOKUPS.with(|map| {
                    let mut map = map.borrow_mut();
                    map.retain(|_, (r, _)| r.upgrade().is_some());
                    map.insert(page.id(), (realm, cb));
                });
            }
            Ok(s.undefined())
        })?
        .value(),
    )?;

    native.set_atom(
        "getToolData",
        s.function("getToolData", |s, _, a| {
            let Some(obj) = a.get(0).as_object() else { return Ok(s.null()) };
            let lookups: Vec<(WeakRealm, Persistent)> = TOOL_LOOKUPS.with(|map| {
                let mut map = map.borrow_mut();
                map.retain(|_, (r, _)| r.upgrade().is_some());
                map.values().map(|(r, cb)| (r.clone(), cb.clone())).collect()
            });
            for (weak_realm, cb) in lookups {
                let Some(realm) = weak_realm.upgrade() else { continue };
                let Ok(ts) = realm.scope() else { continue };
                let Some(f) = cb.get(&ts).as_object() else { continue };
                let Ok(res) = f.call(None, &[ts.rehome(obj.value())]) else { continue };
                let Some(arr) = res.as_object() else { continue };
                let Ok(tp_v) = arr.get_index(0) else { continue };
                let Ok(ti_v) = arr.get_index(1) else { continue };
                let Ok(orig_v) = arr.get_index(2) else { continue };
                let Ok(name_v) = arr.get_index(3) else { continue };
                let tp = tp_v.to_number().unwrap_or(0.0) as u64;
                let ti = ti_v.to_number().unwrap_or(0.0);
                let origin = orig_v.as_string().unwrap_or_default();
                let name = name_v.as_string().unwrap_or_default();
                let out = s.object();
                out.set_atom("targetPageId", s.number(tp as f64))?;
                out.set_atom("toolId", s.number(ti))?;
                out.set_atom("origin", s.string(&origin))?;
                out.set_atom("name", s.string(&name))?;
                return Ok(out.value());
            }
            Ok(s.null())
        })?
        .value(),
    )?;

    native.set_atom(
        "entryPageId",
        s.function("entryPageId", |s, _, _| {
            let entry = pyro_js::entry_realm();
            let id = entry
                .as_ref()
                .and_then(|r| r.scope().ok())
                .and_then(|es| crate::target::page_of(&es).ok())
                .or_else(|| crate::target::page_of(s).ok())
                .map_or(0, |p| p.id());
            Ok(s.number(id as f64))
        })?
        .value(),
    )?;

    native.set_atom(
        "windowProxyById",
        s.function("windowProxyById", |s, _, a| {
            let id = a.get(0).to_number().unwrap_or(0.0) as u64;
            let caller_hint = a.get(1).to_number().unwrap_or(0.0) as u64;
            let Some(page) = page_by_id(id) else { return Ok(s.null()) };
            if !page.is_fully_active() {
                return Ok(s.null());
            }
            if let Some(entry) = pyro_js::entry_realm() {
                if let Ok(es) = entry.scope() {
                    if let Ok(caller_page) = crate::target::page_of(&es) {
                        if caller_page.id() != page.id() {
                            if let Ok(Some(proxy)) = crate::popup::popup_window_proxy(&es, &caller_page, &page) {
                                return Ok(s.rehome(proxy));
                            }
                        }
                    }
                }
            }
            if caller_hint != 0 && caller_hint != page.id() {
                if let Some(caller_page) = page_by_id(caller_hint) {
                    if let Some(realm) = caller_page.main_world_realm() {
                        if let Ok(cs) = realm.scope() {
                            if let Ok(Some(proxy)) = crate::popup::popup_window_proxy(&cs, &caller_page, &page) {
                                return Ok(s.rehome(proxy));
                            }
                        }
                    }
                }
            }
            if let Ok(caller_page) = crate::target::page_of(s) {
                if caller_page.id() != page.id() {
                    if let Ok(Some(proxy)) = crate::popup::popup_window_proxy(s, &caller_page, &page) {
                        return Ok(proxy);
                    }
                }
            }
            let Some(realm) = page.main_world_realm() else { return Ok(s.null()) };
            let Ok(ts) = realm.scope() else { return Ok(s.null()) };
            let global = ts.global().value();
            Ok(Persistent::new(&ts, global).get(s))
        })?
        .value(),
    )?;

    native.set_atom(
        "dispatchTrusted",
        s.function("dispatchTrusted", |s, _, a| {
            crate::cookie_store::events::dispatch_trusted(s, a.get(0), a.get(1))?;
            Ok(s.undefined())
        })?
        .value(),
    )?;

    native.set_atom(
        "queueTask",
        s.function("queueTask", |s, _, a| {
            let Some((page, _)) = doc_of(s, a.get(0)) else { return Ok(s.undefined()) };
            if page.is_disposed() {
                return Ok(s.undefined());
            }
            let cb = Persistent::new(s, a.get(1));
            let realm = s.realm().downgrade();
            let page_clone = Rc::clone(&page);
            page.post_task(Box::new(move || {
                if page_clone.is_disposed() {
                    return;
                }
                let Some(realm) = realm.upgrade() else { return };
                let Ok(ts) = realm.scope() else { return };
                if let Some(f) = cb.get(&ts).as_object() {
                    let _ = f.call(None, &[]);
                }
            }));
            Ok(s.undefined())
        })?
        .value(),
    )?;

    native.set_atom(
        "notifyToolChange",
        s.function("notifyToolChange", |s, _, a| {
            let Some((owner_page, owner_id)) = doc_of(s, a.get(0)) else { return Ok(s.undefined()) };
            if !is_doc_active(&owner_page, owner_id) {
                return Ok(s.undefined());
            }
            let exposed = string_array(a.get(1));
            let owner_origin = serialized_origin(&owner_page);
            let owner_opaque = is_opaque_origin(&owner_page);
            for target in traversable_pages(&owner_page) {
                if !target.is_fully_active() || !crate::permissions_policy::feature_allowed(&target, "tools") {
                    continue;
                }
                let target_origin = serialized_origin(&target);
                let target_opaque = is_opaque_origin(&target);
                let should_notify = if target.id() == owner_page.id() {
                    true
                } else {
                    tool_exposed_to(&owner_origin, owner_opaque, &exposed, &target_origin, target_opaque)
                };
                if !should_notify {
                    continue;
                }
                let target_clone = Rc::clone(&target);
                target.post_task(Box::new(move || {
                    if !target_clone.is_fully_active() {
                        return;
                    }
                    let Some(realm) = target_clone.main_world_realm() else { return };
                    let Ok(ts) = realm.scope() else { return };
                    let Ok(Some(module)) = MODULE.existing(&ts, &target_clone) else { return };
                    let Some(mc) = existing_mc(&ts, &target_clone) else { return };
                    if let Ok(Some(f)) = module.get("_fireToolChange").map(|v| v.as_object()) {
                        let _ = f.call(None, &[mc]);
                    }
                }));
            }
            Ok(s.undefined())
        })?
        .value(),
    )?;

    native.set_atom(
        "scriptingEnabled",
        s.function("scriptingEnabled", |s, _, a| {
            let enabled = doc_of(s, a.get(0)).is_some_and(|(p, _)| !p.scripting_disabled());
            Ok(s.boolean(enabled))
        })?
        .value(),
    )?;

    native.set_atom(
        "setToolActive",
        s.function("setToolActive", |s, _, a| {
            if let Some((page, form_id)) = doc_of(s, a.get(0)) {
                let sub_id = doc_of(s, a.get(1)).map(|(_, id)| id);
                let active = a.get(2).to_bool();
                if !page.is_disposed() {
                    page.dom.borrow_mut().set_tool_active(form_id, sub_id, active);
                }
            }
            Ok(s.undefined())
        })?
        .value(),
    )?;

    native.set_atom(
        "registerFormExecution",
        s.function("registerFormExecution", |s, _, a| {
            let Some((page, form_id)) = doc_of(s, a.get(0)) else {
                return Ok(s.undefined());
            };
            let submitter = doc_of(s, a.get(1)).map(|(_, id)| id);
            let uuid = a.get(2).to_number().unwrap_or(0.0) as u64;
            let autosubmit = a.get(3).to_bool();
            let page_id = page.id();
            ACTIVE_FORM_TOOLS.with(|m| m.borrow_mut().insert((page_id, form_id), uuid));
            FORM_EXEC_STATES.with(|m| {
                m.borrow_mut().insert(
                    uuid,
                    FormExecState {
                        page: Rc::downgrade(&page),
                        form: form_id,
                        submitter,
                        autosubmit,
                        submitting: false,
                        responded: false,
                        js_submitted: false,
                        ignored_unrelated: false,
                    },
                );
            });
            Ok(s.undefined())
        })?
        .value(),
    )?;

    native.set_atom(
        "clearFormExecution",
        s.function("clearFormExecution", |s, _, a| {
            let uuid = a.get(0).to_number().unwrap_or(0.0) as u64;
            clear_form_exec(uuid);
            Ok(s.undefined())
        })?
        .value(),
    )?;

    native.set_atom(
        "agentSubmitForm",
        s.function("agentSubmitForm", |s, _, a| {
            if let Some((page, form_id)) = doc_of(s, a.get(0)) {
                let sub_id = doc_of(s, a.get(1)).map(|(_, id)| id);
                crate::input::submit_form(&page, form_id, sub_id, true);
            }
            Ok(s.undefined())
        })?
        .value(),
    )?;

    native.set_atom(
        "completeLocalExecution",
        s.function("completeLocalExecution", |s, _, a| {
            let uuid = a.get(0).to_number().unwrap_or(0.0) as u64;
            let result = a.get(1).as_string().map(|st| st.to_owned());
            let err = a.get(2).as_string().map(|st| st.to_owned());
            clear_form_exec(uuid);
            complete_execution(uuid, result, err.as_deref());
            Ok(s.undefined())
        })?
        .value(),
    )?;

    native.set_atom(
        "collectTools",
        s.function("collectTools", |s, _, a| {
            let Some((caller_page, caller_id)) = doc_of(s, a.get(0)) else {
                return Ok(s.array(&[])?.value());
            };
            if !is_doc_active(&caller_page, caller_id) {
                return Ok(s.array(&[])?.value());
            }
            let from_origins = string_array(a.get(1));
            let caller_origin = serialized_origin(&caller_page);
            let caller_opaque = is_opaque_origin(&caller_page);
            let mut items = Vec::new();

            for target in traversable_pages(&caller_page) {
                remember_page(&target);
                if !target.is_fully_active() || !crate::permissions_policy::feature_allowed(&target, "tools") {
                    continue;
                }
                let target_origin = serialized_origin(&target);
                let target_opaque = is_opaque_origin(&target);
                let is_same_origin = !caller_opaque && !target_opaque && target_origin == caller_origin;
                let is_same_doc = target.id() == caller_page.id();
                let requested = is_same_doc
                    || is_same_origin
                    || (!target_opaque && from_origins.iter().any(|o| o == &target_origin));
                if !requested {
                    continue;
                }

                let Some(realm) = target.main_world_realm() else { continue };
                let Ok(ts) = realm.scope() else { continue };
                if target.dom.borrow().tool_forms_seen {
                    if let Some(mc) = ensure_mc(&ts, &target) {
                        if let Ok(Some(module)) = MODULE.existing(&ts, &target) {
                            if let Ok(Some(sync_fn)) = module.get("_syncDeclarativeTools").map(|v| v.as_object()) {
                                let _ = sync_fn.call(None, &[mc]);
                            }
                        }
                    }
                }
                let Ok(Some(module)) = MODULE.existing(&ts, &target) else { continue };
                let Some(mc) = existing_mc(&ts, &target) else { continue };
                let Ok(Some(export_fn)) = module.get("_exportTools").map(|v| v.as_object()) else { continue };
                let Ok(exported_val) = export_fn.call(None, &[mc]) else { continue };
                let Some(exported_arr) = exported_val.as_object() else { continue };
                let len = exported_arr.get_atom("length").ok().and_then(|v| v.to_number().ok()).unwrap_or(0.0).max(0.0) as usize;

                for i in 0..len {
                    let Ok(item_val) = exported_arr.get(&i.to_string()) else { continue };
                    let Some(item_obj) = item_val.as_object() else { continue };
                    let exposed = item_obj
                        .get_atom("exposedOrigins")
                        .map(string_array)
                        .unwrap_or_default();
                    let ok = is_same_doc
                        || tool_exposed_to(&target_origin, target_opaque, &exposed, &caller_origin, caller_opaque);
                    if !ok {
                        continue;
                    }
                    items.push(Persistent::new(&ts, item_val).get(s));
                }
            }
            Ok(s.array(&items)?.value())
        })?
        .value(),
    )?;

    native.set_atom(
        "startExecution",
        s.function("startExecution", |s, _, a| {
            let Some((caller_page, caller_id)) = doc_of(s, a.get(0)) else {
                return Ok(s.string("InvalidStateError"));
            };
            if !is_doc_active(&caller_page, caller_id) {
                return Ok(s.string("InvalidStateError"));
            }
            let target_page_id = a.get(1).to_number().unwrap_or(0.0) as u64;
            let Some(target_page) = page_by_id(target_page_id) else {
                return Ok(s.string("InvalidStateError"));
            };
            if !target_page.is_fully_active() {
                return Ok(s.string("InvalidStateError"));
            }
            let in_traversable = traversable_pages(&caller_page).iter().any(|p| p.id() == target_page_id);
            if !in_traversable {
                return Ok(s.string("InvalidStateError"));
            }

            let tool_id = a.get(2).to_number().unwrap_or(0.0);
            let tool_name = a.get(3).as_string().map(|st| st.to_owned()).unwrap_or_default();
            let input_args = a.get(4).as_string().map(|st| st.to_owned()).unwrap_or_else(|| "{}".to_string());
            let caller_origin = serialized_origin(&caller_page);

            // Check that tool still exists and is exposed to caller_origin.
            let tool_available = (|| -> Option<bool> {
                let realm = target_page.main_world_realm()?;
                let ts = realm.scope().ok()?;
                let module = MODULE.existing(&ts, &target_page).ok()??;
                let mc = existing_mc(&ts, &target_page)?;
                let check_fn = module.get("_hasExposedTool").ok()?.as_object()?;
                let res = check_fn
                    .call(None, &[mc, ts.number(tool_id), ts.string(&caller_origin)])
                    .ok()?;
                Some(res.to_bool())
            })()
            .unwrap_or(false);

            if !tool_available {
                return Ok(s.string("NotFoundError"));
            }

            let uuid = NEXT_UUID.with(|c| {
                let v = c.get();
                c.set(v + 1);
                v
            });

            let exec = PendingExecution {
                caller_page_id: caller_page.id(),
                target_page_id,
                caller_page: Rc::downgrade(&caller_page),
                target_page: Rc::downgrade(&target_page),
                tool_name,
                caller_realm: s.realm().downgrade(),
                completion_cb: Persistent::new(s, a.get(5)),
                aborted: false,
            };
            PENDING_EXECUTIONS.with(|m| m.borrow_mut().insert(uuid, exec));

            let target_clone = Rc::clone(&target_page);
            target_page.post_task(Box::new(move || {
                let still_pending = PENDING_EXECUTIONS.with(|m| m.borrow().contains_key(&uuid));
                if !still_pending {
                    return;
                }
                if target_clone.is_disposed() || !target_clone.is_fully_active() {
                    complete_execution(uuid, None, Some("AbortError"));
                    return;
                }
                let Some(realm) = target_clone.main_world_realm() else {
                    complete_execution(uuid, None, Some("AbortError"));
                    return;
                };
                let Ok(ts) = realm.scope() else {
                    complete_execution(uuid, None, Some("AbortError"));
                    return;
                };
                let Ok(Some(module)) = MODULE.existing(&ts, &target_clone) else {
                    complete_execution(uuid, None, Some("NotFoundError"));
                    return;
                };
                let Some(mc) = existing_mc(&ts, &target_clone) else {
                    complete_execution(uuid, None, Some("NotFoundError"));
                    return;
                };
                let Ok(Some(invoke_fn)) = module.get("_invokeTool").map(|v| v.as_object()) else {
                    complete_execution(uuid, None, Some("OperationError"));
                    return;
                };
                let Ok(on_done) = ts.function("onDone", move |_s, _, args| {
                    let result = args.get(0).as_string().map(|st| st.to_owned());
                    let err = args.get(1).as_string().map(|st| st.to_owned());
                    complete_execution(uuid, result, err.as_deref());
                    Ok(_s.undefined())
                }) else {
                    complete_execution(uuid, None, Some("OperationError"));
                    return;
                };
                let _ = invoke_fn.call(
                    None,
                    &[
                        mc,
                        ts.number(tool_id),
                        ts.string(&input_args),
                        ts.number(uuid as f64),
                        on_done.value(),
                    ],
                );
            }));

            Ok(s.number(uuid as f64))
        })?
        .value(),
    )?;

    native.set_atom(
        "cancelExecution",
        s.function("cancelExecution", |s, _, a| {
            let uuid = a.get(0).to_number().unwrap_or(0.0) as u64;
            let info = PENDING_EXECUTIONS.with(|m| {
                let mut map = m.borrow_mut();
                let ex = map.get_mut(&uuid)?;
                ex.aborted = true;
                Some((ex.target_page.clone(), ex.tool_name.clone()))
            });
            let Some((weak_target, tool_name)) = info else {
                return Ok(s.undefined());
            };
            let Some(target_page) = weak_target.upgrade() else {
                PENDING_EXECUTIONS.with(|m| m.borrow_mut().remove(&uuid));
                return Ok(s.undefined());
            };
            if target_page.is_disposed() {
                PENDING_EXECUTIONS.with(|m| m.borrow_mut().remove(&uuid));
                return Ok(s.undefined());
            }
            let target_clone = Rc::clone(&target_page);
            target_page.post_task(Box::new(move || {
                PENDING_EXECUTIONS.with(|m| m.borrow_mut().remove(&uuid));
                cancel_on_target(&target_clone, uuid, &tool_name);
            }));
            Ok(s.undefined())
        })?
        .value(),
    )?;

    Ok(native)
}

fn complete_execution(uuid: u64, result: Option<String>, error: Option<&str>) {
    let Some(ex) = PENDING_EXECUTIONS.with(|m| m.borrow_mut().remove(&uuid)) else {
        return;
    };
    let Some(caller_page) = ex.caller_page.upgrade() else { return };
    if caller_page.is_disposed() {
        return;
    }
    let error = error.map(str::to_owned);
    let realm = ex.caller_realm;
    let cb = ex.completion_cb;
    let caller_clone = Rc::clone(&caller_page);
    caller_page.post_task(Box::new(move || {
        if caller_clone.is_disposed() {
            return;
        }
        let Some(realm) = realm.upgrade() else { return };
        let Ok(s) = realm.scope() else { return };
        if let Some(f) = cb.get(&s).as_object() {
            let r_val = match result {
                Some(ref st) => s.string(st),
                None => s.null(),
            };
            let e_val = match error {
                Some(ref st) => s.string(st),
                None => s.null(),
            };
            let _ = f.call(None, &[r_val, e_val]);
        }
    }));
}

#[allow(dead_code)]
fn _assert_err_type(_: JsError) {}
