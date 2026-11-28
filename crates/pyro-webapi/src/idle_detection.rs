//! Idle Detection (https://wicg.github.io/idle-detection/): `IdleDetector` on windows and dedicated workers, made in JS
//! (idle_detection.js) on a realm's first use and secure-context only (`crate::secure_context::GLOBALS` for windows,
//! the worker install for workers).
//!
//! The data is the document's own: a headless browser has no user but the automation, so the user is idle once no
//! trusted input event reached the document for the detector's threshold (`PageDom::timeline().last_input_time()`,
//! the same record layout-shift's `hadRecentInput` reads), and the screen is never locked. A detector that was not
//! started costs nothing; a started one holds one host timer (the page's media timer: it takes no `setTimeout` id and
//! does not keep the event loop busy, so a page with a detector still goes idle for automation).

use pyro_js::{ClassDef, JsClass, JsResult, Object, Persistent, Scope, Value};

use crate::lazy_module::LazyModule;
use crate::window::WindowHost;

static MODULE: LazyModule = LazyModule {
    key: "lpIdleDetection",
    source: include_str!("idle_detection.js"),
    url: "pyro://internal/idle_detection.js",
    natives: Some(natives),
};

/// `IdleDetector` on a window global.
pub(crate) fn define<W: JsClass>(def: &mut ClassDef<W>)
where
    W::Data: WindowHost,
{
    def.global_value_accessor(
        "IdleDetector",
        |s, w| MODULE.global(s, WindowHost::page(w), "IdleDetector"),
        |s, w, value| crate::lazy_module::replace(s, WindowHost::page(w), "IdleDetector", value),
    );
}

/// The same on a dedicated worker's global (a secure one: the caller checks). `[Exposed=(Window,DedicatedWorker)]`.
pub(crate) fn install_worker(s: &Scope<'_>) -> JsResult<()> {
    struct IdleDetector;
    impl pyro_js::LazyGlobalInterface for IdleDetector {
        const NAME: &'static str = "IdleDetector";
        fn value<'s>(s: &Scope<'s>) -> JsResult<Value<'s>> {
            MODULE.module(s, &crate::target::page_of(s)?)?.get_atom(Self::NAME)
        }
    }
    s.define_lazy_global_interface::<IdleDetector>()
}

fn natives<'s>(s: &Scope<'s>) -> JsResult<Object<'s>> {
    let native = s.object();
    // active(): the realm's document is fully active.
    native.set_atom("active", s.function("active", |s, _, _| Ok(s.boolean(crate::target::page_of(s)?.is_fully_active())))?.value())?;
    // allowed(): the permissions policy allows `idle-detection` (the refusal is reported as a violation).
    native.set_atom(
        "allowed",
        s.function("allowed", |s, _, _| {
            let page = crate::target::page_of(s)?;
            Ok(s.boolean(crate::permissions_policy::check_feature(s, &page, "idle-detection")))
        })?
        .value(),
    )?;
    // permission(): the state of the `idle-detection` permission for the realm's origin.
    native.set_atom(
        "permission",
        s.function("permission", |s, _, _| {
            let page = crate::target::page_of(s)?;
            Ok(s.string(crate::navigator_extras::permission_state(&page, "idle-detection").as_str()))
        })?
        .value(),
    )?;
    // consumeActivation(): whether the document had transient activation; it is spent.
    native.set_atom(
        "consumeActivation",
        s.function("consumeActivation", |s, _, _| {
            let page = crate::target::page_of(s)?;
            let had = page.has_transient_activation();
            if had {
                page.consume_transient_activation();
            }
            Ok(s.boolean(had))
        })?
        .value(),
    )?;
    // lastInput(): when the document last got trusted input, on `performance.now()`'s clock; 0 before the first.
    native.set_atom(
        "lastInput",
        s.function("lastInput", |s, _, _| Ok(s.number(crate::target::page_of(s)?.timeline().last_input_time().unwrap_or(0.0))))?.value(),
    )?;
    // timer(ms, fn) -> id: runs `fn` once after `ms` on a host timer that keeps neither the page's event loop busy nor
    // takes a `setTimeout` id; -1 when the realm has no event loop to time it (a worker), 0 when the host cannot
    // cancel it (nothing to clear).
    native.set_atom(
        "timer",
        s.function("timer", |s, _, args| {
            let page = crate::target::page_of(s)?;
            let delay = crate::util::delay_from_ms(args.get(0).to_number()?);
            let callback = Persistent::new(s, args.get(1));
            let realm = s.realm().downgrade();
            let Some(hooks) = page.hooks() else { return Ok(s.number(-1.0)) };
            let id = hooks.set_media_timer(
                delay,
                Box::new(move || {
                    let Some(realm) = realm.upgrade() else { return };
                    let Ok(s) = realm.scope() else { return };
                    if let Some(f) = callback.get(&s).as_object() {
                        if let Err(e) = f.call(None, &[]) {
                            s.report_exception(&e);
                        }
                    }
                }),
            );
            Ok(s.number(id.map_or(0.0, |id| id as f64)))
        })?
        .value(),
    )?;
    // clearTimer(id): cancels a timer `timer` returned.
    native.set_atom(
        "clearTimer",
        s.function("clearTimer", |s, _, args| {
            let id = args.get(0).to_number()?;
            if id >= 1.0 {
                if let Some(hooks) = crate::target::page_of(s)?.hooks() {
                    hooks.clear_media_timer(id as u64);
                }
            }
            Ok(s.undefined())
        })?
        .value(),
    )?;
    Ok(native)
}
