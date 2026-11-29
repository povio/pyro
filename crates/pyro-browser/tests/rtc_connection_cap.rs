//! The cap on a realm's live RTCPeerConnections holds against a page that replaced
//! `FinalizationRegistry` before the WebRTC module was made (the module is made on first use, and its
//! registry callback frees a connection's slot).

use pyro_browser::*;
use pyro_js::Realm;

fn eval(realm: &Realm, source: &str) -> String {
    let scope = realm.scope().unwrap();
    scope
        .eval(source, Some("rtc-connection-cap.js"), 1)
        .unwrap_or_else(|e| panic!("{}: {}", source, e.details(&scope).text()))
        .to_string()
        .unwrap()
}

fn page() -> (BrowserThread, Realm) {
    let mut t = crate::browser_thread().unwrap();
    let page = t.browser.create_page().unwrap();
    let root = t.browser.page(page).unwrap().main_frame.main_realm().unwrap().clone();
    t.browser.checkpoint();
    (t, root)
}

#[test]
fn a_replaced_finalization_registry_sees_neither_the_release_callback_nor_a_state() {
    let (_t, root) = page();
    let out = eval(
        &root,
        "let cb = null; const held = [];
         globalThis.FinalizationRegistry = class { constructor(f) { cb = f; } register(t, h) { held.push(h); } unregister() {} };
         FinalizationRegistry.prototype.register = function (t, h) { held.push(h); };
         WeakSet.prototype.has = () => true;
         const keep = []; let threw = 'none';
         try {
           for (let i = 0; i < 501; i++) {
             keep.push(new RTCPeerConnection());
             if (cb) cb(held.length ? held.pop() : { counted: true });
           }
         } catch (e) { threw = e.name; }
         `${threw}|${keep.length}|${cb === null}|${held.length}`",
    );
    assert_eq!(out, "OperationError|500|true|0");
}

#[test]
fn closing_a_connection_frees_exactly_one_slot() {
    let (_t, root) = page();
    let out = eval(
        &root,
        "const keep = []; for (let i = 0; i < 500; i++) keep.push(new RTCPeerConnection());
         const full = (() => { try { new RTCPeerConnection(); return 'no'; } catch (e) { return e.name; } })();
         keep[0].close(); keep[0].close();
         const one = (() => { try { keep.push(new RTCPeerConnection()); return 'ok'; } catch (e) { return e.name; } })();
         const again = (() => { try { new RTCPeerConnection(); return 'no'; } catch (e) { return e.name; } })();
         `${full}|${one}|${again}`",
    );
    assert_eq!(out, "OperationError|ok|OperationError");
}
