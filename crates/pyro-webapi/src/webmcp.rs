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
}

thread_local! {
    static NEXT_UUID: Cell<u64> = const { Cell::new(1) };
    static PENDING_EXECUTIONS: RefCell<FxHashMap<u64, PendingExecution>> = RefCell::new(FxHashMap::default());
    static PAGES_BY_ID: RefCell<FxHashMap<u64, Weak<PageDom>>> = RefCell::new(FxHashMap::default());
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
        "windowProxyById",
        s.function("windowProxyById", |s, _, a| {
            let id = a.get(0).to_number().unwrap_or(0.0) as u64;
            let Some(page) = page_by_id(id) else { return Ok(s.null()) };
            if !page.is_fully_active() {
                return Ok(s.null());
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
            let Some(ex) = PENDING_EXECUTIONS.with(|m| m.borrow_mut().remove(&uuid)) else {
                return Ok(s.undefined());
            };
            let Some(target_page) = ex.target_page.upgrade() else {
                return Ok(s.undefined());
            };
            if target_page.is_disposed() {
                return Ok(s.undefined());
            }
            let tool_name = ex.tool_name;
            let target_clone = Rc::clone(&target_page);
            target_page.post_task(Box::new(move || {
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
