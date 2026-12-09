//! Direct Sockets (`TCPSocket`, `UDPSocket`, `TCPServerSocket`, `MulticastController`).
//!
//! Exposed on `[SecureContext, IsolatedContext]` windows and workers when the
//! `direct-sockets` Permissions Policy feature allows it.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use pyro_js::{ClassDef, JsClass, JsError, JsResult, Object, Persistent, RealmId, Scope, Value, WeakRealm};
use pyro_net::direct_sockets::{
    self, AcceptedTcp, SocketEvent, SocketHandle, SocketSink, TcpOptions, TcpServerOptions, UdpOptions,
};
use rustc_hash::FxHashMap;
use serde_json::Value as JsonValue;

use crate::page::PageDom;
use crate::target::page_of;
use crate::window::WindowHost;

const KEY: &str = "lpDirectSockets";

const NAMES: [&str; 4] = ["TCPSocket", "UDPSocket", "TCPServerSocket", "MulticastController"];

macro_rules! lazy_globals {
    ($def:ident) => {
        $def.global_value_accessor("TCPSocket", |s, _| global(s, "TCPSocket"), |s, _, value| replace(s, "TCPSocket", value));
        $def.global_value_accessor("UDPSocket", |s, _| global(s, "UDPSocket"), |s, _, value| replace(s, "UDPSocket", value));
        $def.global_value_accessor(
            "TCPServerSocket",
            |s, _| global(s, "TCPServerSocket"),
            |s, _, value| replace(s, "TCPServerSocket", value),
        );
        $def.global_value_accessor(
            "MulticastController",
            |s, _| global(s, "MulticastController"),
            |s, _, value| replace(s, "MulticastController", value),
        );
    };
}

pub(crate) fn define_globals<W>(def: &mut ClassDef<W>)
where
    W: JsClass,
    W::Data: WindowHost,
{
    lazy_globals!(def);
}

pub(crate) fn define_worker_globals<W: JsClass>(def: &mut ClassDef<W>) {
    lazy_globals!(def);
}

fn global<'s>(s: &Scope<'s>, name: &str) -> JsResult<Value<'s>> {
    debug_assert!(NAMES.contains(&name));
    let page = page_of(s)?;
    if !crate::secure_context::secure(s, &page) || !page.is_cross_origin_isolated() {
        return Ok(s.undefined());
    }
    let value = module(s)?.get(name)?;
    replace(s, name, value)?;
    Ok(value)
}

fn replace(s: &Scope<'_>, name: &str, value: Value<'_>) -> JsResult<()> {
    let page = page_of(s)?;
    let define = page.define_properties.borrow().get(&s.realm_id()).map(|p| p.get(s));
    let target = [s.global().value(), s.string(name), value];
    match define.and_then(|v| v.as_object()) {
        Some(define) => {
            let desc = s.object();
            desc.set_atom("value", value)?;
            desc.set_atom("writable", s.boolean(true))?;
            desc.set_atom("enumerable", s.boolean(false))?;
            desc.set_atom("configurable", s.boolean(true))?;
            define.call(None, &[target[0], target[1], desc.value()])?;
        }
        None => {
            module(s)?.get_atom("define")?.as_object().ok_or_else(unavailable)?.call(None, &target)?;
        }
    }
    Ok(())
}

fn unavailable() -> JsError {
    JsError::Type("Direct Sockets are unavailable".into())
}

fn existing<'s>(s: &Scope<'s>) -> JsResult<Option<Object<'s>>> {
    let holder = crate::worker_scope::module_holder(s, &page_of(s)?)?;
    Ok(s.get_hidden(holder, KEY)?.and_then(|v| v.as_object()))
}

struct SocketEntry {
    page: Weak<PageDom>,
    realm: WeakRealm,
    object: Persistent,
    handle: RefCell<Option<SocketHandle>>,
}

thread_local! {
    static NEXT: Cell<u64> = const { Cell::new(1) };
    static SOCKETS: RefCell<FxHashMap<u64, Rc<SocketEntry>>> = RefCell::new(FxHashMap::default());
    static ACCEPTED: RefCell<FxHashMap<u64, AcceptedTcp>> = RefCell::new(FxHashMap::default());
}

fn next_id() -> u64 {
    NEXT.with(|c| {
        let id = c.get();
        c.set(id.wrapping_add(1).max(1));
        id
    })
}

pub(crate) fn thread_leftover() -> Option<&'static str> {
    if SOCKETS.with(|s| !s.borrow().is_empty()) {
        return Some("direct_sockets::SOCKETS");
    }
    if ACCEPTED.with(|a| !a.borrow().is_empty()) {
        return Some("direct_sockets::ACCEPTED");
    }
    None
}

pub(crate) fn dispose(page: &PageDom) {
    let mut drop_ids = Vec::new();
    SOCKETS.with(|s| {
        for (&id, entry) in s.borrow().iter() {
            if entry.page.upgrade().is_some_and(|p| std::ptr::eq(&*p, page)) {
                if let Some(h) = entry.handle.borrow().as_ref() {
                    h.close();
                }
                drop_ids.push(id);
            }
        }
        let mut map = s.borrow_mut();
        for id in drop_ids {
            map.remove(&id);
        }
    });
}

pub(crate) fn cancel_realm(realm_id: RealmId) {
    let mut drop_ids = Vec::new();
    SOCKETS.with(|s| {
        for (&id, entry) in s.borrow().iter() {
            if entry.realm.upgrade().is_none_or(|r| r.id() == realm_id) {
                if let Some(h) = entry.handle.borrow().as_ref() {
                    h.close();
                }
                drop_ids.push(id);
            }
        }
        let mut map = s.borrow_mut();
        for id in drop_ids {
            map.remove(&id);
        }
    });
}

fn check_direct_sockets_policy(page: &PageDom) -> JsResult<()> {
    if !crate::permissions_policy::feature_allowed(page, "direct-sockets") {
        return Err(JsError::dom("NotAllowedError", "Permissions-Policy: direct-sockets is disabled."));
    }
    Ok(())
}

fn check_multicast_policy(page: &PageDom) -> JsResult<()> {
    if !crate::permissions_policy::feature_allowed(page, "direct-sockets-multicast") {
        return Err(JsError::dom("NotAllowedError", "Permissions-Policy: direct-sockets-multicast is disabled."));
    }
    Ok(())
}

fn json_u32(v: &JsonValue, k: &str) -> Option<u32> {
    v.get(k).and_then(|x| x.as_u64()).and_then(|n| u32::try_from(n).ok())
}

fn json_u16(v: &JsonValue, k: &str) -> Option<u16> {
    v.get(k).and_then(|x| x.as_u64()).and_then(|n| u16::try_from(n).ok())
}

fn json_u8(v: &JsonValue, k: &str) -> Option<u8> {
    v.get(k).and_then(|x| x.as_u64()).and_then(|n| u8::try_from(n).ok())
}

fn json_bool(v: &JsonValue, k: &str) -> Option<bool> {
    v.get(k).and_then(|x| x.as_bool())
}

fn json_str(v: &JsonValue, k: &str) -> Option<String> {
    v.get(k).and_then(|x| x.as_str()).map(str::to_owned)
}

fn register_entry(s: &Scope<'_>, page: &Rc<PageDom>, obj: Value<'_>) -> (u64, SocketSink) {
    let id = next_id();
    let entry = Rc::new(SocketEntry {
        page: Rc::downgrade(page),
        realm: s.realm().downgrade(),
        object: Persistent::new(s, obj),
        handle: RefCell::new(None),
    });
    SOCKETS.with(|m| m.borrow_mut().insert(id, entry));
    let poster = page.remote_poster();
    let sink: SocketSink = Box::new(move |ev| {
        if let Some(ref p) = poster {
            p(Box::new(move || deliver(id, ev)));
        }
    });
    (id, sink)
}

fn deliver(id: u64, event: SocketEvent) {
    let entry = SOCKETS.with(|m| m.borrow().get(&id).cloned());
    let Some(entry) = entry else { return };
    let remove = matches!(event, SocketEvent::OpenFailed { .. } | SocketEvent::Closed);
    call_deliver(&entry, |s| match event {
        SocketEvent::TcpOpened { local_address, local_port, remote_address, remote_port } => Ok((
            "tcpOpened",
            [
                s.string(&local_address),
                s.number(f64::from(local_port)),
                s.string(&remote_address),
                s.number(f64::from(remote_port)),
            ],
        )),
        SocketEvent::TcpServerOpened { local_address, local_port } => Ok((
            "tcpServerOpened",
            [s.string(&local_address), s.number(f64::from(local_port)), s.undefined(), s.undefined()],
        )),
        SocketEvent::TcpServerAccepted { accepted, local_address, local_port, remote_address, remote_port } => {
            let aid = next_id();
            ACCEPTED.with(|m| m.borrow_mut().insert(aid, accepted));
            Ok((
                "tcpServerAccepted",
                [
                    s.number(aid as f64),
                    s.string(&local_address),
                    s.number(f64::from(local_port)),
                    s.string(&remote_address),
                    // `d` is unused here; pass remote_port via 4th slot if needed
                ],
            ))
            .map(|(k, mut arr)| {
                arr[3] = s.string(&remote_address);
                let _ = remote_port;
                (k, arr)
            })
        }
        SocketEvent::UdpOpened { local_address, local_port, remote_address, remote_port } => Ok((
            "udpOpened",
            [
                s.string(&local_address),
                s.number(f64::from(local_port)),
                remote_address.as_deref().map_or_else(|| s.undefined(), |v| s.string(v)),
                remote_port.map_or_else(|| s.undefined(), |p| s.number(f64::from(p))),
            ],
        )),
        SocketEvent::OpenFailed { error } => Ok(("openFailed", [s.string(&error), s.undefined(), s.undefined(), s.undefined()])),
        SocketEvent::Data { bytes, remote_address, remote_port } => {
            let arr = crate::encoding::uint8_array(s, &bytes)?;
            Ok((
                "data",
                [
                    arr,
                    remote_address.as_deref().map_or_else(|| s.undefined(), |v| s.string(v)),
                    remote_port.map_or_else(|| s.undefined(), |p| s.number(f64::from(p))),
                    s.undefined(),
                ],
            ))
        }
        SocketEvent::ReadClosed => Ok(("readClosed", [s.undefined(), s.undefined(), s.undefined(), s.undefined()])),
        SocketEvent::ReadError(e) => Ok(("readError", [s.string(&e), s.undefined(), s.undefined(), s.undefined()])),
        SocketEvent::WriteAck(wid) => Ok(("writeAck", [s.number(wid as f64), s.undefined(), s.undefined(), s.undefined()])),
        SocketEvent::WriteError(wid, e) => Ok(("writeError", [s.number(wid as f64), s.string(&e), s.undefined(), s.undefined()])),
        SocketEvent::MulticastAck(op_id, res) => match res {
            Ok(()) => Ok(("multicastAck", [s.number(op_id as f64), s.boolean(true), s.undefined(), s.undefined()])),
            Err(e) => Ok(("multicastAck", [s.number(op_id as f64), s.boolean(false), s.string(&e), s.undefined()])),
        },
        SocketEvent::Closed => Ok(("closed", [s.undefined(), s.undefined(), s.undefined(), s.undefined()])),
    });
    if remove {
        SOCKETS.with(|m| m.borrow_mut().remove(&id));
    }
}

fn call_deliver(
    entry: &SocketEntry,
    args: impl for<'s> FnOnce(&Scope<'s>) -> JsResult<(&'static str, [Value<'s>; 4])>,
) {
    let Some(page) = entry.page.upgrade() else { return };
    if page.is_disposed() {
        return;
    }
    let Some(realm) = entry.realm.upgrade() else { return };
    let Ok(s) = realm.scope() else { return };
    let run = || -> JsResult<()> {
        let module = existing(&s)?.ok_or_else(unavailable)?;
        let deliver_fn = module.get_atom("deliver")?.as_object().ok_or_else(unavailable)?;
        let (kind, [a, b, c, d]) = args(&s)?;
        deliver_fn.call(None, &[entry.object.get(&s), s.string(kind), a, b, c, d])?;
        Ok(())
    };
    if let Err(error) = run() {
        s.report_exception(&error);
    }
}

fn module<'s>(s: &Scope<'s>) -> JsResult<Object<'s>> {
    if let Some(m) = existing(s)? {
        return Ok(m);
    }
    let page = page_of(s)?;
    let holder = crate::worker_scope::module_holder(s, &page)?;
    let native = s.object();

    native.set_atom(
        "openTcp",
        s.function("openTcp", |s, _, a| {
            let page = page_of(s)?;
            check_direct_sockets_policy(&page)?;
            let obj = a.get(0);
            let host = a.get(1).to_string()?;
            let port = a.get(2).to_number()? as u16;
            let opts: JsonValue = serde_json::from_str(&a.get(3).to_string()?)
                .map_err(|_| JsError::Type("Invalid TCPSocketOptions".into()))?;
            let (id, sink) = register_entry(s, &page, obj);
            let handle = direct_sockets::open_tcp(
                host,
                port,
                TcpOptions {
                    no_delay: json_bool(&opts, "noDelay").unwrap_or(false),
                    send_buffer_size: json_u32(&opts, "sendBufferSize"),
                    receive_buffer_size: json_u32(&opts, "receiveBufferSize"),
                },
                sink,
            );
            SOCKETS.with(|m| {
                if let Some(e) = m.borrow().get(&id) {
                    *e.handle.borrow_mut() = Some(handle);
                }
            });
            Ok(s.number(id as f64))
        })?
        .value(),
    )?;

    native.set_atom(
        "openTcpServer",
        s.function("openTcpServer", |s, _, a| {
            let page = page_of(s)?;
            check_direct_sockets_policy(&page)?;
            let obj = a.get(0);
            let host = a.get(1).to_string()?;
            let opts: JsonValue = serde_json::from_str(&a.get(2).to_string()?)
                .map_err(|_| JsError::Type("Invalid TCPServerSocketOptions".into()))?;
            let (id, sink) = register_entry(s, &page, obj);
            let handle = direct_sockets::open_tcp_server(
                host,
                TcpServerOptions {
                    local_port: json_u16(&opts, "localPort"),
                    backlog: json_u32(&opts, "backlog"),
                    ipv6_only: json_bool(&opts, "ipv6Only"),
                },
                sink,
            );
            SOCKETS.with(|m| {
                if let Some(e) = m.borrow().get(&id) {
                    *e.handle.borrow_mut() = Some(handle);
                }
            });
            Ok(s.number(id as f64))
        })?
        .value(),
    )?;

    native.set_atom(
        "acceptTcp",
        s.function("acceptTcp", |s, _, a| {
            let page = page_of(s)?;
            let obj = a.get(0);
            let aid = a.get(1).to_number()? as u64;
            let accepted = ACCEPTED.with(|m| m.borrow_mut().remove(&aid)).ok_or_else(unavailable)?;
            let (id, sink) = register_entry(s, &page, obj);
            let handle = direct_sockets::accept_tcp(accepted, sink);
            SOCKETS.with(|m| {
                if let Some(e) = m.borrow().get(&id) {
                    *e.handle.borrow_mut() = Some(handle);
                }
            });
            Ok(s.number(id as f64))
        })?
        .value(),
    )?;

    native.set_atom(
        "openUdp",
        s.function("openUdp", |s, _, a| {
            let page = page_of(s)?;
            check_direct_sockets_policy(&page)?;
            let obj = a.get(0);
            let opts: JsonValue = serde_json::from_str(&a.get(1).to_string()?)
                .map_err(|_| JsError::Type("Invalid UDPSocketOptions".into()))?;
            let multicast_time_to_live = json_u8(&opts, "multicastTimeToLive");
            let multicast_loopback = json_bool(&opts, "multicastLoopback");
            let multicast_allow_address_sharing = json_bool(&opts, "multicastAllowAddressSharing");
            if multicast_time_to_live.is_some()
                || multicast_loopback.is_some()
                || multicast_allow_address_sharing.is_some()
            {
                check_multicast_policy(&page)?;
            }
            let (id, sink) = register_entry(s, &page, obj);
            let handle = direct_sockets::open_udp(
                UdpOptions {
                    remote_address: json_str(&opts, "remoteAddress"),
                    remote_port: json_u16(&opts, "remotePort"),
                    local_address: json_str(&opts, "localAddress"),
                    local_port: json_u16(&opts, "localPort"),
                    ipv6_only: json_bool(&opts, "ipv6Only"),
                    send_buffer_size: json_u32(&opts, "sendBufferSize"),
                    receive_buffer_size: json_u32(&opts, "receiveBufferSize"),
                    multicast_time_to_live,
                    multicast_loopback,
                    multicast_allow_address_sharing,
                },
                sink,
            );
            SOCKETS.with(|m| {
                if let Some(e) = m.borrow().get(&id) {
                    *e.handle.borrow_mut() = Some(handle);
                }
            });
            Ok(s.number(id as f64))
        })?
        .value(),
    )?;

    native.set_atom(
        "write",
        s.function("write", |s, _, a| {
            let id = a.get(0).to_number()? as u64;
            let wid = a.get(1).to_number()? as u64;
            let bytes = crate::encoding::buffer_source_bytes(s, a.get(2))?
                .ok_or_else(|| JsError::Type("Expected BufferSource".into()))?;
            let remote_address = (!a.get(3).is_undefined()).then(|| a.get(3).to_string()).transpose()?;
            let remote_port = (!a.get(4).is_undefined()).then(|| a.get(4).to_number().map(|n| n as u16)).transpose()?;
            let target = remote_address.zip(remote_port);
            SOCKETS.with(|m| {
                if let Some(e) = m.borrow().get(&id) {
                    if let Some(h) = e.handle.borrow().as_ref() {
                        h.write(wid, bytes, target);
                    }
                }
            });
            Ok(s.undefined())
        })?
        .value(),
    )?;

    native.set_atom(
        "joinGroup",
        s.function("joinGroup", |s, _, a| {
            let page = page_of(s)?;
            check_multicast_policy(&page)?;
            let id = a.get(0).to_number()? as u64;
            let op_id = a.get(1).to_number()? as u64;
            let addr = a.get(2).to_string()?;
            SOCKETS.with(|m| {
                if let Some(e) = m.borrow().get(&id) {
                    if let Some(h) = e.handle.borrow().as_ref() {
                        h.join_group(op_id, addr);
                    }
                }
            });
            Ok(s.undefined())
        })?
        .value(),
    )?;

    native.set_atom(
        "leaveGroup",
        s.function("leaveGroup", |s, _, a| {
            let page = page_of(s)?;
            check_multicast_policy(&page)?;
            let id = a.get(0).to_number()? as u64;
            let op_id = a.get(1).to_number()? as u64;
            let addr = a.get(2).to_string()?;
            SOCKETS.with(|m| {
                if let Some(e) = m.borrow().get(&id) {
                    if let Some(h) = e.handle.borrow().as_ref() {
                        h.leave_group(op_id, addr);
                    }
                }
            });
            Ok(s.undefined())
        })?
        .value(),
    )?;

    native.set_atom(
        "closeRead",
        s.function("closeRead", |s, _, a| {
            let id = a.get(0).to_number()? as u64;
            SOCKETS.with(|m| {
                if let Some(e) = m.borrow().get(&id) {
                    if let Some(h) = e.handle.borrow().as_ref() {
                        h.close_read();
                    }
                }
            });
            Ok(s.undefined())
        })?
        .value(),
    )?;

    native.set_atom(
        "closeSocket",
        s.function("closeSocket", |s, _, a| {
            let id = a.get(0).to_number()? as u64;
            SOCKETS.with(|m| {
                if let Some(e) = m.borrow().get(&id) {
                    if let Some(h) = e.handle.borrow().as_ref() {
                        h.close();
                    }
                }
            });
            Ok(s.undefined())
        })?
        .value(),
    )?;

    native.set_atom(
        "multicastAllowed",
        s.function("multicastAllowed", |s, _, _| {
            let page = page_of(s)?;
            Ok(s.boolean(crate::permissions_policy::feature_allowed(&page, "direct-sockets-multicast")))
        })?
        .value(),
    )?;

    native.set_atom(
        "streamConstructors",
        s.function("streamConstructors", |s, _, _| {
            let streams = crate::streams::module(s, &page_of(s)?)?;
            Ok(s.array(&[streams.get_atom("ReadableStream")?, streams.get_atom("WritableStream")?])?.value())
        })?
        .value(),
    )?;

    let factory = s.eval(include_str!("direct_sockets.js"), Some("pyro://direct_sockets.js"), 1)?;
    let module = factory.as_object().ok_or_else(unavailable)?.call(None, &[native.value()])?;
    s.set_hidden(holder, KEY, module)?;
    module.as_object().ok_or_else(unavailable)
}
