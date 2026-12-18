//! Window members owned by pyro-webapi (pyro-browser owns the Window class,
//! location/history and timers) plus Navigator and Screen.

use std::rc::Rc;

use pyro_js::{ClassDef, JsClass, JsError, JsResult, NoParent, Scope, Value};

use crate::page::PageDom;
use crate::target::EventTargetData;
use crate::util::*;

/// Implemented by pyro-browser's Window data.
pub trait WindowHost {
    fn page(&self) -> &Rc<PageDom>;
    fn event_target(&self) -> &EventTargetData;
}

/// Named access on the Window object: the names of the document's tree, behind
/// the global's own properties.
pub(crate) struct WindowNamedProperties(pub(crate) Rc<PageDom>);

impl pyro_js::NamedProperties for WindowNamedProperties {
    fn may_resolve(&self, name: pyro_js::NameUnits<'_>) -> bool {
        let page = &self.0;
        let hash = match name {
            pyro_js::NameUnits::Latin1(n) => pyro_dom::window_name_hash(n.iter().map(|&u| u16::from(u))),
            pyro_js::NameUnits::Utf16(n) => pyro_dom::window_name_hash(n.iter().copied()),
        };
        let dom_hit = page.dom.try_borrow().is_ok_and(|dom| dom.window_name_may_exist(page.document(), hash));
        dom_hit || page.hooks().is_some_and(|hooks| hooks.named_child_may_exist(hash))
    }

    fn resolve<'s>(&self, s: &Scope<'s>, name: &str) -> JsResult<Option<Value<'s>>> {
        let page = &self.0;
        let doc = page.document();
        // Navigable containers named by `name` (their child navigable's target name) stand for
        // their child window, which comes first: iframe, frame, and an object or embed showing a
        // document. An object or embed without one is a named element itself; an iframe or frame
        // without one names nothing.
        // HTML "document-tree child navigable target name property set": check document-tree child
        // navigables' target names first (including dynamically set `window.name`). If the first
        // child with this name is cross-origin, it shadows any later same-origin child with the same name.
        let mut child_shadowed = false;
        if let Some(child_win) = page.named_child_window(s, name) {
            match child_win {
                Some(window) => {
                    crate::popup::note_window_access(page, "named");
                    return Ok(Some(window));
                }
                None => child_shadowed = true,
            }
        }
        let named = page.dom.borrow().window_named_elements(doc, name).js()?;
        let kinds: Vec<Option<bool>> = {
            let dom = page.dom.borrow();
            named
                .iter()
                .map(|&el| {
                    dom.element(el).ok().and_then(|e| {
                        let local = &*e.name.local;
                        let container = e.is_html()
                            && matches!(local, "iframe" | "frame" | "object" | "embed")
                            && e.attr("name") == Some(name);
                        // Some(keeps itself without a window)
                        container.then(|| matches!(local, "object" | "embed"))
                    })
                })
                .collect()
        };
        if !child_shadowed {
            for (&el, kind) in named.iter().zip(&kinds) {
                if kind.is_some() {
                    if let Some(window) = page.frame_window(s, el)? {
                        // COOP access reporting: another window read a named property of this one.
                        crate::popup::note_window_access(page, "named");
                        return Ok(Some(window));
                    }
                }
            }
        }
        let found: Vec<_> =
            named.iter().zip(&kinds).filter(|(_, kind)| kind.unwrap_or(true)).map(|(&el, _)| el).collect();
        if !found.is_empty() {
            crate::popup::note_window_access(page, "named");
        }
        match found[..] {
            [] => Ok(None),
            [el] => Ok(Some(crate::node::wrap_node(s, page, el)?.value())),
            _ => {
                let kind = crate::collections::CollectionKind::WindowNamed(name.to_owned());
                Ok(Some(crate::collections::collection(s, page, doc, kind)?.value()))
            }
        }
    }
}

/// `Window.scroll()`, `scrollTo()` (`operation`) and `scrollBy()` (`by`): returns a scroll
/// promise (Chrome's `Promise<ScrollResult>`), settled when a smooth scroll ends.
fn window_scroll<'s>(
    s: &pyro_js::Scope<'s>,
    page: &Rc<PageDom>,
    a: &pyro_js::Args<'_>,
    operation: &str,
    by: bool,
) -> JsResult<pyro_js::Value<'s>> {
    let options = crate::layout_api::scroll_options(a, operation, "Window", to_scroll_offset)?;
    crate::layout_api::window_scroll(s, page, options, by)
}

/// Setter of a [Replaceable] attribute of a window or worker global:
/// assignment shadows it with an own data property.
pub fn replace_window_attribute<'s>(
    s: &pyro_js::Scope<'s>,
    page: &crate::page::PageDom,
    name: &str,
    value: pyro_js::Value<'s>,
) -> pyro_js::JsResult<()> {
    let define = page
        .define_properties
        .borrow()
        .get(&s.realm_id())
        .map(|p| p.get(s))
        .or_else(|| {
            s.global()
                .get_atom("Object")
                .ok()
                .and_then(|o| o.as_object())
                .and_then(|o| o.get_atom("defineProperty").ok())
        });
    let define = define
        .and_then(|v| v.as_object())
        .ok_or_else(|| pyro_js::JsError::Type(format!("window.{name} cannot be replaced in this realm").into()))?;
    let desc = s.object();
    desc.set_atom("value", value)?;
    for k in ["writable", "enumerable", "configurable"] {
        desc.set(k, s.boolean(true))?;
    }
    define.call(None, &[s.global().value(), s.string(name), desc.value()])?;
    Ok(())
}

/// A lazily made interface object settling on the window: an own data
/// property, writable and configurable but not enumerable, as Web IDL
/// interface objects are (the getter of a `global_value_accessor` and its
/// assignment both end here).
pub fn replace_window_interface<'s>(
    s: &pyro_js::Scope<'s>,
    page: &crate::page::PageDom,
    name: &str,
    value: pyro_js::Value<'s>,
) -> pyro_js::JsResult<()> {
    let define = page
        .define_properties
        .borrow()
        .get(&s.realm_id())
        .map(|p| p.get(s))
        .or_else(|| {
            s.global()
                .get_atom("Object")
                .ok()
                .and_then(|o| o.as_object())
                .and_then(|o| o.get_atom("defineProperty").ok())
        });
    let define = define
        .and_then(|v| v.as_object())
        .ok_or_else(|| pyro_js::JsError::Type(format!("window.{name} cannot be replaced in this realm").into()))?;
    let desc = s.object();
    desc.set_atom("value", value)?;
    desc.set_atom("writable", s.boolean(true))?;
    desc.set_atom("enumerable", s.boolean(false))?;
    desc.set_atom("configurable", s.boolean(true))?;
    define.call(None, &[s.global().value(), s.string(name), desc.value()])?;
    Ok(())
}

/// Makes `name` the global's own interface-object property (writable,
/// configurable, not enumerable) with `value`: what a lazily made
/// interface's accessor turns into on its first read or an assignment.
pub fn define_global_interface<'s>(
    s: &pyro_js::Scope<'s>,
    page: &crate::page::PageDom,
    name: &str,
    value: pyro_js::Value<'s>,
) -> pyro_js::JsResult<()> {
    let define = page
        .define_properties
        .borrow()
        .get(&s.realm_id())
        .map(|p| p.get(s))
        .or_else(|| {
            s.global()
                .get_atom("Object")
                .ok()
                .and_then(|o| o.as_object())
                .and_then(|o| o.get_atom("defineProperty").ok())
        });
    let define = define
        .and_then(|v| v.as_object())
        .ok_or_else(|| pyro_js::JsError::Type(format!("{name} is unavailable in this realm").into()))?;
    let desc = s.object();
    desc.set_atom("value", value)?;
    desc.set_atom("writable", s.boolean(true))?;
    desc.set_atom("enumerable", s.boolean(false))?;
    desc.set_atom("configurable", s.boolean(true))?;
    define.call(None, &[s.global().value(), s.string(name), desc.value()])?;
    Ok(())
}

/// Whether [`crate::install`] makes `document` and `window` the global's own
/// constant attributes (patched JavaScriptCore). A Window class then leaves
/// them out of its prototype, as WebIDL does for [LegacyUnforgeable] members.
pub fn has_window_constants() -> bool {
    pyro_js::Capabilities::detect().global_constants
}

/// Adds pyro-webapi's Window members to pyro-browser's `Window` class.
pub fn define_members<W>(def: &mut ClassDef<W>)
where
    W: JsClass,
    W::Data: WindowHost,
{
    crate::handlers::define_window(def);
    macro_rules! bar_prop {
        ($property:literal, $slot:literal) => {
            def.global_accessor($property, |s, w| bar_prop(s, w.page(), $slot),
                |s, w, value| replace_window_attribute(s, w.page(), $property, value));
        };
    }
    bar_prop!("locationbar", 5);
    bar_prop!("menubar", 6);
    bar_prop!("personalbar", 7);
    bar_prop!("scrollbars", 8);
    bar_prop!("statusbar", 9);
    bar_prop!("toolbar", 10);
    // `install` makes `document` the global's own constant attribute where
    // the JavaScriptCore can (`has_window_constants`). Otherwise (the system
    // framework) this getter serves it: the lean dispatch, which finds the
    // window's node wrapper in the document's slot.
    if !has_window_constants() {
        def.pure_getter_typed("document", pyro_js::GetterResult::ObjectOrNull, |s, w| {
            Ok(crate::node::wrap_node(s, w.page(), w.page().document())?.value())
        });
    }
    // `window.event` (DOM "current event"), [Replaceable]: assignment shadows
    // it with an own data property on the global object.
    def.global_accessor(
        "event",
        |s, _w| crate::target::current_event(s),
        |s, w, value| replace_window_attribute(s, w.page(), "event", value),
    );
    def.global_getter("indexedDB", |s, w| crate::indexeddb::window_factory(s, w.page()));
    def.global_getter("cookieStore", |s, w| crate::cookie_store::member(s, w.page(), "cookieStore"));
    // `caches` and `crypto` (WindowOrWorkerGlobalScope) are on the window itself, not on Window.prototype.
    def.global_getter("caches", |s, w| crate::cache_storage::caches(s, w.page()));
    def.getter("localStorage", |s, w| crate::storage::window_storage(s, w.page(), false));
    def.getter("sessionStorage", |s, w| crate::storage::window_storage(s, w.page(), true));
    def.global_getter("customElements", |s, w| crate::custom::registry(s, w.page()));
    def.global_getter("navigator", |s, w| navigator(s, w.page()));
    def.global_getter("crypto", |s, _w| crate::crypto::crypto_value(s));
    def.global_getter("orientation", |s, w| Ok(s.number(compat_orientation(w.page()))));
    // [Replaceable]: assignment shadows it with an own data property.
    def.global_accessor(
        "clientInformation",
        |s, w| navigator(s, w.page()),
        |s, w, value| replace_window_attribute(s, w.page(), "clientInformation", value),
    );
    // `[LegacyWindowAlias=...]` Window-only aliases (`webkitURL` -> `URL`, `HTMLDocument` -> `Document`):
    // data properties of the global (writable, configurable, not enumerable) made on first read.
    macro_rules! legacy_window_alias {
        ($alias:literal => $target:literal) => {
            def.global_value_accessor(
                $alias,
                |s, w| {
                    let value = s.global().get_atom($target)?;
                    crate::lazy_module::replace(s, w.page(), $alias, value)?;
                    Ok(value)
                },
                |s, w, v| crate::lazy_module::replace(s, w.page(), $alias, v),
            );
        };
    }
    legacy_window_alias!("webkitURL" => "URL");
    legacy_window_alias!("HTMLDocument" => "Document");
    // Interfaces made by navigator_extras.js (Keyboard Lock/Map, the Virtual Keyboard API, Permissions): data
    // properties of the global, made on first read (WebIDL: an interface object has no getter). `Keyboard` and
    // `VirtualKeyboard` are [SecureContext] (secure_context.rs removes them from an insecure window).
    macro_rules! extras_interface {
        ($($name:literal),+) => {$(
            def.global_value_accessor(
                $name,
                |s, w| {
                    let value = crate::navigator_extras::member(s, w.page(), $name)?;
                    crate::lazy_module::replace(s, w.page(), $name, value)?;
                    Ok(value)
                },
                |s, w, v| crate::lazy_module::replace(s, w.page(), $name, v),
            );
        )+};
    }
    extras_interface!(
        "ClipboardItem",
        "Clipboard",
        "ClipboardChangeEvent",
        "Keyboard",
        "KeyboardLayoutMap",
        "VirtualKeyboard",
        "Permissions",
        "PermissionStatus",
        "Ink",
        "DelegatedInkTrailPresenter",
        "EyeDropper",
        "PushManager",
        "PushSubscription",
        "PushSubscriptionOptions",
        "PaymentManager",
        "LanguageModel",
        "LanguageDetector",
        "Summarizer",
        "Translator",
        "Writer",
        "Rewriter",
        "Proofreader",
        "DecisionModel",
        "SemanticEmbedder",
        "CrashReportContext",
        "Viewport",
        "Serial",
        "SerialPort",
        "HID",
        "Notification",
        "HIDDevice",
        "HIDConnectionEvent",
        "HIDInputReportEvent",
        "MIDIAccess",
        "MIDIMessageEvent",
        "MIDIInputMap",
        "MIDIOutputMap",
        "MIDIPort",
        "MIDIInput",
        "MIDIOutput",
        "MIDIConnectionEvent",
        "FileSystem",
        "FileSystemEntry",
        "FileSystemFileEntry",
        "FileSystemDirectoryEntry",
        "FileSystemDirectoryReader",
        "ContentIndex",
        "NavigatorManagedData",
        "SyncManager",
        "PeriodicSyncManager",
        "BackgroundFetchManager",
        "BackgroundFetchRegistration",
        "BackgroundFetchRecord",
        "SpeechGrammar",
        "SpeechGrammarList",
        "SpeechSynthesis",
        "SpeechSynthesisVoice",
        "SpeechSynthesisUtterance",
        "SpeechSynthesisEvent",
        "SpeechSynthesisErrorEvent"
    );
    macro_rules! speech_recognition_global {
        ($name:literal) => {
            def.global_value_accessor(
                $name,
                |s, w| {
                    if !w.page().is_fully_active() || !crate::secure_context::secure(s, w.page()) {
                        return Ok(s.undefined());
                    }
                    let value = crate::navigator_extras::member(s, w.page(), $name)?;
                    crate::lazy_module::replace(s, w.page(), $name, value)?;
                    Ok(value)
                },
                |s, w, v| crate::lazy_module::replace(s, w.page(), $name, v),
            );
        };
    }
    speech_recognition_global!("SpeechRecognition");
    speech_recognition_global!("SpeechRecognitionErrorEvent");
    speech_recognition_global!("SpeechRecognitionAlternative");
    speech_recognition_global!("SpeechRecognitionResult");
    speech_recognition_global!("SpeechRecognitionResultList");
    speech_recognition_global!("SpeechRecognitionEvent");
    speech_recognition_global!("SpeechRecognitionPhrase");
    def.global_getter("speechSynthesis", |s, w| crate::navigator_extras::member(s, w.page(), "speechSynthesis"));
    def.global_getter("pushManager", |s, w| crate::navigator_extras::member(s, w.page(), "windowPushManager"));
    def.global_getter("subApps", |s, w| {
        let p = w.page();
        let key = pyro_js::IdentityKey(p.same_object_id() | (1 << 57), 8);
        same_object(s, p, key, || s.wrap::<SubApps>(LivePage(p.clone()), Some(key)))
    });
    def.global_getter("crashReport", |s, w| {
        if !w.page().is_fully_active() {
            return Ok(s.null());
        }
        crate::navigator_extras::member(s, w.page(), "crashReport")
    });
    def.accessor(
        "viewport",
        |s, w| crate::navigator_extras::member(s, w.page(), "viewport"),
        |s, w, value| replace_window_attribute(s, w.page(), "viewport", value),
    );
    def.promise_method("showOpenFilePicker", 0, |s, w, a| show_file_picker(s, w.page(), a.get(0), true));
    def.promise_method("showSaveFilePicker", 0, |s, w, a| show_file_picker(s, w.page(), a.get(0), true));
    def.promise_method("showDirectoryPicker", 0, |s, w, a| show_file_picker(s, w.page(), a.get(0), false));
    def.promise_method("getScreenDetails", 0, |s, w, _a| get_screen_details(s, w.page()));
    def.promise_method("minimize", 0, |s, w, _a| window_control_unavailable(s, w.page()));
    def.promise_method("maximize", 0, |s, w, _a| window_control_unavailable(s, w.page()));
    def.promise_method("restore", 0, |s, w, _a| window_control_unavailable(s, w.page()));
    def.promise_method("setResizable", 1, |s, w, a| {
        if a.len() == 0 {
            return Err(JsError::Type("Failed to execute 'setResizable' on 'Window': 1 argument required, but only 0 present.".into()));
        }
        let _ = a.get(0).to_bool();
        window_control_unavailable(s, w.page())
    });
    // Geolocation interfaces: data properties once read. GeolocationPosition and GeolocationCoordinates are
    // [SecureContext]; the other two are exposed everywhere.
    macro_rules! geolocation_global {
        ($name:literal, $secure:expr) => {
            def.global_value_accessor(
                $name,
                |s, w| {
                    let page = crate::window::WindowHost::page(w);
                    if $secure && !crate::secure_context::secure(s, page) {
                        return Ok(s.undefined());
                    }
                    crate::navigator_extras::global(s, page, $name)
                },
                |s, w, value| crate::lazy_module::replace(s, crate::window::WindowHost::page(w), $name, value),
            );
        };
    }
    geolocation_global!("Geolocation", false);
    geolocation_global!("GeolocationPositionError", false);
    geolocation_global!("GeolocationPosition", true);
    geolocation_global!("NavigatorUAData", true);
    geolocation_global!("GeolocationCoordinates", true);
    geolocation_global!("HIDDevice", true);
    geolocation_global!("HIDConnectionEvent", true);
    geolocation_global!("HIDInputReportEvent", true);
    geolocation_global!("NDEFMessage", true);
    geolocation_global!("NDEFRecord", true);
    geolocation_global!("NDEFReader", true);
    geolocation_global!("NDEFReadingEvent", true);
    geolocation_global!("FaceDetector", true);
    geolocation_global!("BarcodeDetector", true);
    geolocation_global!("TextDetector", true);
    crate::streams::define_globals(def);
    crate::scheduler::define_global(def);
    crate::observable::define_globals(def);
    crate::lazy_module::lazy_globals!(def, crate::view_transition::MODULE, "ViewTransition", "ViewTransitionTypeSet");
    crate::crypto::define_globals(def);
    crate::storage_manager::define_globals(def);
    crate::storage_manager::define_file_system_globals(def);
    crate::service_worker::define_globals(def);
    crate::cache_storage::define_globals(def);
    crate::event_source::define_globals(def);
    crate::websocket::define_globals(def);
    crate::webtransport::define_globals(def);
    crate::direct_sockets::define_globals(def);
    crate::indexeddb::define_globals(def);
    crate::editing_globals::define_globals(def);
    crate::font_loading::define_globals(def);
    crate::web_locks::define_globals(def);
    crate::media_devices::define_globals(def);
    crate::credentials::define_globals(def);
    crate::wake_lock::define_globals(def);
    crate::battery::define_globals(def);
    crate::webmcp::define_globals(def);
    crate::fedcm::define_globals(def);
    crate::sensors::define_globals(def);
    crate::media_stream::define_globals(def);
    crate::media_recorder::define_globals(def);
    crate::rtc::define_globals(def);
    crate::webxr::define_globals(def);
    crate::media_session::define_globals(def);
    crate::remote_playback::define_globals(def);
    crate::font_access::define_globals(def);
    crate::presentation::define_globals(def);
    crate::usb::define_globals(def);
    crate::bluetooth::define_globals(def);
    crate::sframe::define_globals(def);
    crate::media_capabilities::define_globals(def);
    crate::network_information::define_globals(def);
    crate::paint_worklet::define_globals(def);
    crate::audio_worklet::define_globals(def);
    crate::lazy_module::lazy_globals!(def, crate::pseudo_element::MODULE, "CSSPseudoElement");
    crate::typed_om::define_globals(def);
    crate::css_parser_api::define_globals(def);
    crate::trusted_types::define_globals(def);
    crate::trusted_types::define_parser_options_global(def);
    def.global_value_accessor(
        "CustomStateSet",
        |s, w| crate::internals::custom_state_set_global(s, w.page()),
        |s, w, value| crate::lazy_module::replace(s, w.page(), "CustomStateSet", value),
    );
    // `Highlight` and `HighlightRegistry` (CSS Custom Highlight API), made on first use.
    def.global_value_accessor(
        "Highlight",
        |s, w| crate::highlights::global(s, w.page(), "Highlight"),
        |s, w, value| crate::highlights::replace_global(s, w.page(), "Highlight", value),
    );
    def.global_value_accessor(
        "HighlightRegistry",
        |s, w| crate::highlights::global(s, w.page(), "HighlightRegistry"),
        |s, w, value| crate::highlights::replace_global(s, w.page(), "HighlightRegistry", value),
    );
    // The `CSS` namespace object, made on its first read (most realms never
    // read it); assignment shadows it with a data property.
    def.accessor(
        "CSS",
        |s, w| {
            let value = css_namespace(s)?;
            crate::typed_om::add_factories(s, w.page(), value)?;
            crate::css_parser_api::add_methods(s, w.page(), value)?;
            css_namespace_property(s, w.page(), value)?;
            Ok(value)
        },
        |s, w, value| css_namespace_property(s, w.page(), value),
    );
    crate::animations::define_globals(def);
    crate::reporting::define(def);
    crate::audio_decoder::define(def);
    crate::sanitizer::define(def);
    crate::pressure::define(def);
    crate::idle_detection::define(def);
    crate::profiler::define(def);
    crate::audio_encoder::define(def);
    crate::video_encoder::define(def);
    crate::image_decoder::define(def);
    crate::canvas::define_globals(def);
    crate::media::define_globals(def);
    crate::media_source::define_globals(def);
    crate::eme::define_globals(def);
    crate::payment::define_globals(def);
    crate::pip::define_globals(def);
    crate::webaudio::define_globals(def);
    crate::webnn::define_globals(def);
    def.accessor(
        "screen",
        |s, w| {
            let key = pyro_js::IdentityKey(w.page().same_object_id() | (1 << 57), 1);
            same_object(s, w.page(), key, || s.wrap::<Screen>(LivePage(w.page().clone()), Some(key)))
        },
        |s, w, v| replace_window_attribute(s, w.page(), "screen", v),
    );
    def.accessor(
        "visualViewport",
        |s, w| {
            let key = viewport_identity(w.page(), ViewportTarget::VisualViewport);
            same_object(s, w.page(), key, || {
                s.wrap::<VisualViewport>(ViewportTargetData::new(w.page(), ViewportTarget::VisualViewport), Some(key))
            })
        },
        |s, w, v| replace_window_attribute(s, w.page(), "visualViewport", v),
    );
    def.getter("persistentWidgetOpener", |s, _w| Ok(s.null()));
    def.method("getComputedStyle", 1, |s, _, a| {
        let element = s.unwrap::<crate::node::Element>(a.get(0))
            .ok_or_else(|| JsError::Type("Window.getComputedStyle requires an Element".into()))?;
        Ok(crate::layout_api::get_computed_style(s, element.page(), element.id, a.get(1))?.value())
    });
    def.method("matchMedia", 1, |s, w, a| {
        let q = arg_string(&a, 0, "Window.matchMedia")?;
        Ok(crate::layout_api::match_media(s, w.page(), q)?.value())
    });
    def.method("getSelection", 0, |s, w, _a| crate::range::get_selection(s, w.page()));
    // pyro: the legacy `find(string, caseSensitive, backwards, wrapAround)` (not in a standard):
    // selects the next match within one text node after the selection (before it, backwards)
    // and answers whether there was one.
    def.method("find", 0, |s, w, a| {
        let needle = if a.len() == 0 { String::new() } else { crate::util::dom_string(a.get(0))? };
        let flag = |i: usize| a.len() > i && a.get(i).to_bool();
        Ok(s.boolean(find_text(w.page(), &needle, flag(1), flag(2), flag(3))))
    });
    def.method("open", 0, |s, w, a| window_open(s, w.page(), &a));
    def.accessor("innerWidth", |s, w| Ok(s.number(window_size(w.page()).0 as f64)), |s, w, v| replace_window_attribute(s, w.page(), "innerWidth", v));
    def.accessor("innerHeight", |s, w| Ok(s.number(window_size(w.page()).1 as f64)), |s, w, v| replace_window_attribute(s, w.page(), "innerHeight", v));
    // The device: the window itself under mobile emulation, as in Chrome.
    // [Replaceable] CSSOM View attributes: setting shadows with an own data property.
    def.accessor("outerWidth", |s, w| Ok(s.number(w.page().layout().device_viewport().width as f64)), |s, w, v| replace_window_attribute(s, w.page(), "outerWidth", v));
    def.accessor("outerHeight", |s, w| Ok(s.number(w.page().layout().device_viewport().height as f64)), |s, w, v| replace_window_attribute(s, w.page(), "outerHeight", v));
    def.accessor("devicePixelRatio", |s, w| Ok(s.number(w.page().layout().device_pixel_ratio())), |s, w, v| replace_window_attribute(s, w.page(), "devicePixelRatio", v));
    def.accessor("scrollX", |s, w| {
        crate::animation_events::layout_flush(w.page(), w.page().document());
        Ok(s.number(w.page().layout.borrow().scroll_x() as f64))
    }, |s, w, v| replace_window_attribute(s, w.page(), "scrollX", v));
    def.accessor("scrollY", |s, w| {
        crate::animation_events::layout_flush(w.page(), w.page().document());
        Ok(s.number(w.page().layout.borrow().scroll_y() as f64))
    }, |s, w, v| replace_window_attribute(s, w.page(), "scrollY", v));
    def.accessor("pageXOffset", |s, w| {
        crate::animation_events::layout_flush(w.page(), w.page().document());
        Ok(s.number(w.page().layout.borrow().scroll_x() as f64))
    }, |s, w, v| replace_window_attribute(s, w.page(), "pageXOffset", v));
    def.accessor("pageYOffset", |s, w| {
        crate::animation_events::layout_flush(w.page(), w.page().document());
        Ok(s.number(w.page().layout.borrow().scroll_y() as f64))
    }, |s, w, v| replace_window_attribute(s, w.page(), "pageYOffset", v));
    def.accessor("screenX", |s, w| Ok(s.number(f64::from(w.page().screen_position().0))), |s, w, v| replace_window_attribute(s, w.page(), "screenX", v));
    def.accessor("screenY", |s, w| Ok(s.number(f64::from(w.page().screen_position().1))), |s, w, v| replace_window_attribute(s, w.page(), "screenY", v));
    def.accessor("screenLeft", |s, w| Ok(s.number(f64::from(w.page().screen_position().0))), |s, w, v| replace_window_attribute(s, w.page(), "screenLeft", v));
    def.accessor("screenTop", |s, w| Ok(s.number(f64::from(w.page().screen_position().1))), |s, w, v| replace_window_attribute(s, w.page(), "screenTop", v));
    // The scroll methods return promises (Chrome's `Promise<ScrollResult>`): a bad argument
    // rejects.
    def.promise_method("scroll", 0, |s, w, a| window_scroll(s, w.page(), &a, "scroll", false));
    def.promise_method("scrollTo", 0, |s, w, a| window_scroll(s, w.page(), &a, "scrollTo", false));
    def.promise_method("scrollBy", 0, |s, w, a| window_scroll(s, w.page(), &a, "scrollBy", true));
    def.pure_method("atob", 1, |s, _w, a| {
        a.require(1, "Window.atob")?;
        crate::encoding::atob_js(s, a.get(0))
    });
    def.pure_method("btoa", 1, |s, _w, a| {
        a.require(1, "Window.btoa")?;
        crate::encoding::btoa_js(s, a.get(0))
    });
    def.global_getter("frameElement", |s, _w| Ok(s.null()));
    def.global_getter("fence", |s, _w| Ok(s.null()));
    def.global_getter("opener", |s, _w| Ok(s.null()));
    def.global_getter("closed", |s, w| Ok(s.boolean(w.page().is_window_closed())));
    // `status`: the empty string until a script sets it (no status bar shows it); a set value
    // reads back, as an own data property of the window.
    def.global_accessor(
        "status",
        |s, _w| Ok(s.string("")),
        |s, w, v| {
            let v = s.string(&crate::util::dom_string(v)?);
            // The own property goes on the calling realm's global: only a window's own script
            // can store one (another window's assignment is dropped).
            if !crate::target::page_of(s).is_ok_and(|p| Rc::ptr_eq(&p, w.page())) {
                return Ok(());
            }
            replace_window_attribute(s, w.page(), "status", v)
        },
    );
    def.global_getter("length", |s, _w| Ok(s.number(0.0)));
    // [Replaceable] (WindowOrWorkerGlobalScope): assignment shadows it with
    // an own data property; the document's origin is left as it is.
    def.accessor(
        "origin",
        |s, w| {
            let url = w.page().dom.borrow().document_data(w.page().document()).map(|d| d.url.to_string()).unwrap_or_default();
            Ok(s.string(
                &pyro_net::Url::parse(&url).map(|u| u.origin().ascii_serialization()).unwrap_or_else(|_| "null".into()),
            ))
        },
        |s, w, value| replace_window_attribute(s, w.page(), "origin", value),
    );
    // The CrossOriginProperties methods tell COOP access reporting when another window calls them
    // (`note_window_access`: one thread-local read unless a COOP reporting endpoint exists).
    def.method("focus", 0, |s, w, _a| {
        crate::popup::note_window_call(w.page(), "focus");
        crate::input::focus_window_from_script(w.page(), crate::target::page_of(s).ok().as_deref());
        Ok(s.undefined())
    });
    def.method("blur", 0, |s, w, _a| {
        crate::popup::note_window_call(w.page(), "blur");
        Ok(s.undefined())
    });
    // CSSOM View: a popup's size and position follow the script; any other window ignores them.
    // (The window is as large as its viewport here: no chrome around it.)
    def.method("resizeTo", 2, |s, w, a| window_resize(s, w.page(), &a, "resizeTo", false));
    def.method("resizeBy", 2, |s, w, a| window_resize(s, w.page(), &a, "resizeBy", true));
    def.method("moveTo", 2, |s, w, a| window_move(s, w.page(), &a, "moveTo", false));
    def.method("moveBy", 2, |s, w, a| window_move(s, w.page(), &a, "moveBy", true));
    def.method("print", 0, |s, _w, _a| Ok(s.undefined()));
    // pyro: css-sizing-4 responsive iframes: a responsively embedded document (one that opted in with
    // `<meta name="responsive-embedded-sizing">`) in a child frame asks its iframe to take its
    // content's size again. That size is read whenever the embedder reads its layout or renders
    // (`PageDom::sync_responsive_frames`), so nothing is queued; anything else throws (WPT css-sizing
    // `responsive-iframe/responsive-iframe-request-resize-error`).
    def.method("requestResize", 0, |s, w, _a| {
        let page = w.page();
        let embedded = page.is_nested_frame() && page.dom.borrow().is_responsively_embedded(page.document());
        if !embedded {
            return Err(JsError::dom(
                "NotAllowedError",
                "Failed to execute 'requestResize' on 'Window': The document is not responsively embedded.",
            ));
        }
        Ok(s.undefined())
    });
    // The embedder may block until the dialog is answered (CDP with a
    // session that has Page enabled); otherwise each returns what a
    // dismissed one gives (Chrome's results when Playwright auto-dismisses)
    // and is reported (CDP Page.javascriptDialogOpening).
    def.method("alert", 0, |s, w, a| {
        dialog(w.page(), "alert", a.get(0), None)?;
        Ok(s.undefined())
    });
    def.method("confirm", 0, |s, w, a| {
        let answer = dialog(w.page(), "confirm", a.get(0), None)?;
        Ok(s.boolean(answer.is_some_and(|a| a.accept)))
    });
    def.method("prompt", 0, |s, w, a| {
        let default = a.get(1);
        let default = if default.is_undefined() { String::new() } else { default.to_string()? };
        match dialog(w.page(), "prompt", a.get(0), Some(default))? {
            Some(answer) if answer.accept => Ok(s.string(&answer.prompt_text)),
            _ => Ok(s.null()),
        }
    });
    // HTML `window.stop()`: "stop loading" the navigable. The embedder cancels its ongoing
    // navigation and aborts the document (no more parsing, no DOMContentLoaded, load or
    // pageshow); an aborted document's readiness is "complete" at once (Chromium, WPT
    // abort-document-load, window-stop-in-image-load-handler).
    def.method("stop", 0, |s, w, _a| {
        let page = w.page().clone();
        if let Some(hooks) = page.hooks() {
            hooks.stop_loading();
            let doc = page.document();
            if page.ready_state(doc) != "complete" {
                crate::lifecycle::set_ready_state(&page, doc, "complete");
            }
        }
        Ok(s.undefined())
    });
    // Closes a script-closable top-level browsing context (a popup); the
    // embedder decides and closes the page later. No-op elsewhere.
    def.method("close", 0, |s, w, _a| {
        crate::popup::note_window_call(w.page(), "close");
        close_window_from_script(w.page());
        Ok(s.undefined())
    });
    def.method("postMessage", 1, |s, w, a| post_message_to_self(s, w.page(), &a).map(|()| s.undefined()));
}

/// Closes `page` if it is a script-closable top-level browsing context not yet closed.
pub fn close_window_from_script(page: &Rc<PageDom>) {
    if page.is_script_closable() && !page.is_window_closed() {
        crate::lifecycle::before_unload(page);
        page.set_window_closed(true);
        page.close_window();
    }
}

/// The two `long` arguments of `resizeTo`/`resizeBy`/`moveTo`/`moveBy` (WebIDL conversion).
fn window_long_pair(a: &pyro_js::Args<'_>, name: &str) -> JsResult<(i32, i32)> {
    if a.len() < 2 {
        return Err(JsError::Type(format!("Failed to execute '{name}' on 'Window': 2 arguments required, but only {} present.", a.len()).into()));
    }
    let long = |v: pyro_js::Value<'_>| -> JsResult<i32> {
        let n = v.to_number()?;
        Ok(if n.is_finite() { n.trunc().clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32 } else { 0 })
    };
    Ok((long(a.get(0))?, long(a.get(1))?))
}

fn window_resize<'s>(s: &Scope<'s>, page: &Rc<PageDom>, a: &pyro_js::Args<'s>, name: &str, by: bool) -> JsResult<Value<'s>> {
    let (x, y) = window_long_pair(a, name)?;
    if !page.is_script_sizable_window() || page.is_prerendering() {
        return Ok(s.undefined());
    }
    // Document Picture-in-Picture: the page may resize its window only while it has a user activation.
    if page.is_document_pip() && !page.has_transient_activation() {
        return Err(JsError::dom("NotAllowedError", format!("Failed to execute '{name}' on 'Window': Resizing a Picture-in-Picture window requires a user gesture.")));
    }
    let device = page.device_viewport();
    let screen = (device.screen_width.unwrap_or(device.width), device.screen_height.unwrap_or(device.height));
    let (width, height) = if by { (i64::from(device.width) + i64::from(x), i64::from(device.height) + i64::from(y)) } else { (i64::from(x), i64::from(y)) };
    // (At least one CSS pixel, at most the screen.)
    let fit = |size: i64, screen: u32| size.clamp(1, i64::from(screen.max(1))) as u32;
    page.resize_window(fit(width, screen.0), fit(height, screen.1));
    Ok(s.undefined())
}

fn window_move<'s>(s: &Scope<'s>, page: &Rc<PageDom>, a: &pyro_js::Args<'s>, name: &str, by: bool) -> JsResult<Value<'s>> {
    let (x, y) = window_long_pair(a, name)?;
    // A Picture-in-Picture window stays where the browser put it.
    if !page.is_script_sizable_window() || page.is_document_pip() || page.is_prerendering() {
        return Ok(s.undefined());
    }
    let device = page.device_viewport();
    let (is_popup, left, top) = page.window_chrome();
    let (left, top) = if by { (left.saturating_add(x), top.saturating_add(y)) } else { (x, y) };
    // (Kept on the screen.)
    let room = |screen: Option<u32>, size: u32| screen.unwrap_or(size).saturating_sub(size) as i32;
    page.set_window_chrome(is_popup, left.clamp(0, room(device.screen_width, device.width)), top.clamp(0, room(device.screen_height, device.height)));
    Ok(s.undefined())
}

/// `postMessage` of a window outside a frame tree, which only reaches
/// itself (the embedder's Window class replaces it with a frame-aware one).
pub fn post_message_to_self<'s>(s: &Scope<'s>, page: &Rc<PageDom>, a: &pyro_js::Args<'s>) -> JsResult<()> {
    let key = page.origin_key();
    let call = crate::window_message::post_message_args(s, a, &key)?;
    let realm = page.main_world_realm().unwrap_or_else(|| s.realm());
    let deliver = call.target_origin.allows(&key);
    crate::window_message::send_window_message(
        s,
        call.message,
        call.options,
        page,
        &realm,
        Some(key),
        None,
        deliver,
        call.delegate,
        call.activation,
    )
}

/// A Window [SameObject] attribute value for this realm: looked up by
/// `key`, otherwise created by `make` and kept alive until the realm (or
/// page) is disposed, so expandos and `defineProperty` overrides persist.
pub(crate) fn same_object<'s>(
    s: &Scope<'s>,
    page: &PageDom,
    key: pyro_js::IdentityKey,
    make: impl FnOnce() -> JsResult<pyro_js::Object<'s>>,
) -> JsResult<Value<'s>> {
    if let Some(o) = s.lookup_identity(key) {
        return Ok(o.value());
    }
    let object = make()?;
    let realm = s.realm_id();
    // The holder is a private null-prototype object written by index, so no
    // page-visible method or prototype setter can intercept retention.
    let existing = page.same_objects.borrow().get(&realm).map(|(h, n)| (h.get(s), *n));
    let (holder, index) = match existing.and_then(|(h, n)| Some((h.as_object()?, n))) {
        Some(found) => found,
        None => {
            let holder = s.object();
            holder.set_prototype(s.null());
            page.same_objects.borrow_mut().insert(realm, (pyro_js::Persistent::new(s, holder.value()), 0));
            (holder, 0)
        }
    };
    holder.set_index(index, object.value())?;
    if let Some(entry) = page.same_objects.borrow_mut().get_mut(&realm) {
        entry.1 = index + 1;
    }
    Ok(object.value())
}

pub(crate) fn navigator<'s>(s: &Scope<'s>, page: &Rc<PageDom>) -> JsResult<Value<'s>> {
    let key = pyro_js::IdentityKey(page.same_object_id() | (1 << 57), 0);
    same_object(s, page, key, || s.wrap::<Navigator>(LivePage(page.clone()), Some(key)))
}

pub(crate) fn user_agent(page: &PageDom) -> String {
    if let Some(ua) = page.identity.borrow().value.as_ref().map(|v| &v.user_agent).filter(|s| !s.is_empty()) {
        return ua.clone();
    }
    page.net.borrow().as_ref().map(|n| n.user_agent()).unwrap_or_else(|| pyro_net::NetConfig::default().user_agent)
}

/// `navigator.platform`: the override's, else the host's.
pub(crate) fn platform(page: &PageDom) -> String {
    let identity = page.identity.borrow();
    identity
        .value
        .as_ref()
        .and_then(|v| v.platform.clone())
        .unwrap_or_else(|| {
            if cfg!(target_os = "macos") {
                "MacIntel"
            } else if cfg!(target_os = "windows") {
                "Win32"
            } else {
                "Linux x86_64"
            }
            .into()
        })
}

/// HTML "navigator compatibility mode": Chrome if the user agent string contains "Chrome", else WebKit if it
/// contains "WebKit", else Gecko.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CompatibilityMode {
    Chrome,
    WebKit,
    Gecko,
}

fn compatibility_mode(user_agent: &str) -> CompatibilityMode {
    if user_agent.contains("Chrome") {
        CompatibilityMode::Chrome
    } else if user_agent.contains("WebKit") {
        CompatibilityMode::WebKit
    } else {
        CompatibilityMode::Gecko
    }
}

#[derive(Default)]
pub(crate) struct NamedFallbackState {
    pub(crate) observer_id: Option<pyro_dom::mutation::ObserverId>,
    pub(crate) realms: rustc_hash::FxHashMap<
        pyro_js::RealmId,
        (pyro_js::WeakRealm, rustc_hash::FxHashMap<String, usize>),
    >,
}

fn is_named_element_tag(dom: &pyro_dom::Dom, id: pyro_dom::NodeId) -> bool {
    dom.tag_name_parts(id).ok().flatten().is_some_and(|(local, is_html)| {
        is_html && matches!(local.as_ref(), "embed" | "form" | "frame" | "iframe" | "img" | "object")
    })
}

fn push_unique_name(name: &str, seen: &mut rustc_hash::FxHashSet<String>, out: &mut Vec<String>) {
    if !name.is_empty() && seen.insert(name.to_owned()) {
        out.push(name.to_owned());
    }
}

fn collect_named_subtree(
    dom: &pyro_dom::Dom,
    root: pyro_dom::NodeId,
    seen: &mut rustc_hash::FxHashSet<String>,
    out: &mut Vec<String>,
) {
    if !dom.is_alive(root) || dom.element(root).is_err() {
        return;
    }
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if let Ok(Some(id_val)) = dom.get_attribute(id, "id") {
            push_unique_name(id_val, seen, out);
        }
        if is_named_element_tag(dom, id) {
            if let Ok(Some(name_val)) = dom.get_attribute(id, "name") {
                push_unique_name(name_val, seen, out);
            }
        }
        if let Ok(children) = dom.element_children(id) {
            for child in children {
                stack.push(child);
            }
        }
    }
}

fn collect_named_fallback_initial(dom: &pyro_dom::Dom, doc_id: pyro_dom::NodeId) -> Vec<String> {
    let Ok(Some(root)) = dom.document_element(doc_id) else {
        return Vec::new();
    };
    let mut seen = rustc_hash::FxHashSet::default();
    let mut out = Vec::new();
    collect_named_subtree(dom, root, &mut seen, &mut out);
    out
}

fn has_window_properties_chain(_s: &Scope<'_>) -> bool {
    pyro_js::Realm::can_set_global_chain()
}

fn define_data_prop(
    s: &Scope<'_>,
    define_prop: Option<&pyro_js::Object<'_>>,
    g: &pyro_js::Object<'_>,
    name: &str,
    val: Value<'_>,
) -> JsResult<()> {
    if let Some(define_prop) = define_prop {
        let desc = s.object();
        desc.set_atom("value", val)?;
        desc.set_atom("writable", s.boolean(true))?;
        desc.set_atom("enumerable", s.boolean(true))?;
        desc.set_atom("configurable", s.boolean(true))?;
        define_prop.call(None, &[g.value(), s.string(name), desc.value()])?;
    } else {
        g.set(name, val)?;
    }
    Ok(())
}

fn sync_named_fallback_names(s: &Scope<'_>, page: &Rc<PageDom>, names: &[String]) -> JsResult<()> {
    if names.is_empty() || page.is_disposed() {
        return Ok(());
    }
    let g = s.global();
    let Some(obj_ctor) = g.get_atom("Object")?.as_object() else {
        return Ok(());
    };
    let Some(gopd) = obj_ctor.get_atom("getOwnPropertyDescriptor")?.as_object() else {
        return Ok(());
    };
    let Some(define_prop) = page
        .define_properties
        .borrow()
        .get(&s.realm_id())
        .map(|p| p.get(s))
        .and_then(|v| v.as_object())
    else {
        return Ok(());
    };
    let realm_id = s.realm_id();
    for name in names {
        if name.is_empty() {
            continue;
        }
        let name_js = s.string(name);
        let desc = gopd.call(Some(obj_ctor), &[g.value(), name_js])?;
        let own_ptr = page
            .named_fallback
            .borrow()
            .realms
            .get(&realm_id)
            .and_then(|(_, m)| m.get(name).copied());
        let is_ours = if let Some(desc_obj) = desc.as_object() {
            let cur_get = desc_obj.get_atom("get").ok().map(|v| v.as_raw() as usize);
            match (own_ptr, cur_get) {
                (Some(expected), Some(actual)) if expected == actual => true,
                _ => continue,
            }
        } else {
            false
        };
        let resolved = pyro_js::NamedProperties::resolve(&WindowNamedProperties(page.clone()), s, name)?;
        if resolved.is_none() {
            if is_ours {
                let _ = g.delete(name);
                if let Some((_, map)) = page.named_fallback.borrow_mut().realms.get_mut(&realm_id) {
                    map.remove(name);
                }
            }
            continue;
        }
        if is_ours || g.has(name) {
            continue;
        }
        let name_for_get = name.clone();
        let get = s.function("get", move |s, _, _| {
            let Ok(page) = crate::target::page_of(s) else {
                return Ok(s.undefined());
            };
            if page.is_disposed() {
                return Ok(s.undefined());
            }
            let resolved = pyro_js::NamedProperties::resolve(&WindowNamedProperties(page.clone()), s, &name_for_get)?;
            if let Some(v) = resolved {
                return Ok(v);
            }
            let g = s.global();
            if let Ok(Some(obj_ctor)) = g.get_atom("Object").map(|v| v.as_object()) {
                if let Ok(Some(gopd)) = obj_ctor.get_atom("getOwnPropertyDescriptor").map(|v| v.as_object()) {
                    if let Ok(desc) = gopd.call(Some(obj_ctor), &[g.value(), s.string(&name_for_get)]) {
                        if let Some(desc_obj) = desc.as_object() {
                            let expected = page
                                .named_fallback
                                .borrow()
                                .realms
                                .get(&s.realm_id())
                                .and_then(|(_, m)| m.get(&name_for_get).copied());
                            if let (Some(exp), Ok(cur)) = (expected, desc_obj.get_atom("get")) {
                                if cur.as_raw() as usize == exp {
                                    let _ = g.delete(&name_for_get);
                                    if let Some((_, map)) = page.named_fallback.borrow_mut().realms.get_mut(&s.realm_id()) {
                                        map.remove(&name_for_get);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            Ok(s.undefined())
        })?;
        let name_for_set = name.clone();
        let set = s.function("set", move |s, _, args| {
            let g = s.global();
            let val = args.get(0);
            let page = crate::target::page_of(s)?;
            let dp = page
                .define_properties
                .borrow()
                .get(&s.realm_id())
                .map(|p| p.get(s))
                .and_then(|v| v.as_object());
            let _ = define_data_prop(s, dp.as_ref(), &g, &name_for_set, val);
            if let Some((_, map)) = page.named_fallback.borrow_mut().realms.get_mut(&s.realm_id()) {
                map.remove(&name_for_set);
            }
            Ok(s.undefined())
        })?;
        let desc = s.object();
        desc.set_atom("get", get.value())?;
        desc.set_atom("set", set.value())?;
        desc.set_atom("enumerable", s.boolean(false))?;
        desc.set_atom("configurable", s.boolean(true))?;
        if define_prop.call(None, &[g.value(), name_js, desc.value()]).is_ok() {
            page.named_fallback
                .borrow_mut()
                .realms
                .entry(realm_id)
                .or_insert_with(|| (s.realm().downgrade(), Default::default()))
                .1
                .insert(name.clone(), get.as_raw() as usize);
        }
    }
    Ok(())
}

pub(crate) fn ensure_named_fallback_observer(page: &PageDom) {
    let mut nf = page.named_fallback.borrow_mut();
    if nf.observer_id.is_some() {
        return;
    }
    let mut dom = page.dom.borrow_mut();
    let id = dom.create_observer();
    let _ = dom.observe(
        id,
        page.document(),
        pyro_dom::mutation::ObserveInit {
            child_list: true,
            attributes: Some(true),
            character_data: Some(false),
            subtree: true,
            attribute_old_value: Some(true),
            character_data_old_value: Some(false),
            attribute_filter: Some(vec!["id".to_owned(), "name".to_owned()]),
        },
    );
    nf.observer_id = Some(id);
}

pub(crate) fn process_named_fallback_records(page: &Rc<PageDom>, obs_id: pyro_dom::mutation::ObserverId) {
    let records = page.dom.borrow_mut().take_records(obs_id);
    if records.is_empty() {
        return;
    }
    let mut seen = rustc_hash::FxHashSet::default();
    let mut names = Vec::new();
    {
        let dom = page.dom.borrow();
        for rec in &records {
            match rec.kind {
                pyro_dom::mutation::RecordKind::Attributes => {
                    if let Some(old) = &rec.old_value {
                        push_unique_name(old, &mut seen, &mut names);
                    }
                    if let Some(attr) = &rec.attribute_name {
                        if dom.is_alive(rec.target) {
                            if let Ok(Some(cur)) = dom.get_attribute(rec.target, attr) {
                                push_unique_name(cur, &mut seen, &mut names);
                            }
                        }
                    }
                }
                pyro_dom::mutation::RecordKind::ChildList => {
                    for &id in rec.added.iter().chain(rec.removed.iter()) {
                        collect_named_subtree(&dom, id, &mut seen, &mut names);
                    }
                }
                pyro_dom::mutation::RecordKind::CharacterData => {}
            }
        }
    }
    if names.is_empty() {
        return;
    }
    let targets: Vec<_> = page
        .named_fallback
        .borrow()
        .realms
        .values()
        .filter_map(|(w, _)| w.upgrade())
        .collect();
    for realm in targets {
        if !realm.is_disposed() && !realm.is_deferred() {
            if let Ok(s) = realm.scope() {
                let _ = sync_named_fallback_names(&s, page, &names);
            }
        }
    }
}

/// Fallback for engines without `WindowProperties` in the global prototype chain
/// (e.g. unpatched system JavaScriptCore): tracks `id` and qualifying `name`
/// attributes via a native DOM observer and exposes them as configurable,
/// non-enumerable accessors on `globalThis` without shadowing JS globals or
/// prototype members.
fn install_named_properties_fallback(s: &Scope<'_>) -> JsResult<()> {
    if has_window_properties_chain(s) {
        return Ok(());
    }
    let Ok(page) = crate::target::page_of(s) else {
        return Ok(());
    };
    if page.is_disposed() {
        return Ok(());
    }
    page.named_fallback
        .borrow_mut()
        .realms
        .entry(s.realm_id())
        .or_insert_with(|| (s.realm().downgrade(), Default::default()));
    ensure_named_fallback_observer(&page);
    let initial = {
        let dom = page.dom.borrow();
        collect_named_fallback_initial(&dom, page.document())
    };
    sync_named_fallback_names(s, &page, &initial)?;
    Ok(())
}

/// Removes the Gecko-mode-only members (`taintEnabled()`, `oscpu`) from a window whose user agent is in
/// Chrome or WebKit mode, so `'oscpu' in navigator` is false there. Run when the realm is set up, so a user
/// agent override (CDP `Emulation.setUserAgentOverride`) applies to the documents loaded after it.
pub(crate) fn apply_compatibility_mode(s: &Scope<'_>, page: &PageDom) -> JsResult<()> {
    install_named_properties_fallback(s)?;
    if compatibility_mode(&user_agent(page)) == CompatibilityMode::Gecko {
        return Ok(());
    }
    s.delete_prototype_members::<Navigator>(&["taintEnabled", "oscpu"])
}

/// Wrapper passed to `[SameObject]` globals (`Navigator`, `Screen`) so accesses after
/// initial `about:blank` Window adoption (`adopt_window`) resolve against the active `PageDom`.
pub struct LivePage(pub Rc<PageDom>);
impl LivePage {
    pub(crate) fn page(&self) -> Rc<PageDom> {
        self.0.active_page()
    }
}

pub struct Navigator;
impl JsClass for Navigator {
    const NAME: &'static str = "Navigator";
    type Data = LivePage;
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.getter("userAgent", |s, p| Ok(s.string(&user_agent(&p.page()))));
        def.getter("appVersion", |s, p| {
            let ua = user_agent(&p.page());
            Ok(s.string(ua.strip_prefix("Mozilla/").unwrap_or(&ua)))
        });
        def.getter("appName", |s, _p| Ok(s.string("Netscape")));
        def.getter("appCodeName", |s, _p| Ok(s.string("Mozilla")));
        def.getter("product", |s, _p| Ok(s.string("Gecko")));
        // HTML "navigator compatibility mode" (NavigatorID): the mode follows the user agent string, so
        // a Chrome or WebKit UA gets those engines' constants and a Gecko-mode one Gecko's.
        def.getter("productSub", |s, p| {
            Ok(s.string(if compatibility_mode(&user_agent(&p.page())) == CompatibilityMode::Gecko { "20100101" } else { "20030107" }))
        });
        def.getter("vendor", |s, p| {
            Ok(s.string(match compatibility_mode(&user_agent(&p.page())) {
                CompatibilityMode::Chrome => "Google Inc.",
                CompatibilityMode::WebKit => "Apple Computer, Inc.",
                CompatibilityMode::Gecko => "",
            }))
        });
        // Gecko mode only (`apply_compatibility_mode` removes both from the other modes' navigators).
        def.method("taintEnabled", 0, |s, _p, _a| Ok(s.boolean(false)));
        def.getter("oscpu", |s, p| {
            let platform = platform(&p.page());
            Ok(s.string(if platform.starts_with("Mac") { "Intel Mac OS X 10.15" } else { platform.as_str() }))
        });
        def.getter("vendorSub", |s, _p| Ok(s.string("")));
        def.getter("platform", |s, p| Ok(s.string(&platform(&p.page()))));
        def.getter("language", |s, p| Ok(s.string(&languages(&p.page())[0])));
        def.getter("languages", |s, p| {
            let langs = languages(&p.page());
            let mut vals = pyro_js::RootedVec::new();
            for lang in langs {
                vals.push(s, s.string(&lang));
            }
            let arr = s.array(&vals.iter(s).collect::<Vec<_>>())?;
            if let Some(obj) = s.global().get_atom("Object")?.as_object() {
                if let Some(freeze) = obj.get_atom("freeze")?.as_object() {
                    freeze.call(Some(obj), &[arr.value()])?;
                }
            }
            Ok(arr.value())
        });
        def.getter("onLine", |s, p| Ok(s.boolean(!p.page().net.borrow().as_ref().is_some_and(|n| n.settings().offline))));
        def.getter("cookieEnabled", |s, _p| Ok(s.boolean(true)));
        def.getter("hardwareConcurrency", |s, _p| Ok(s.number(4.0)));
        def.getter("cpuPerformance", |s, _p| Ok(s.number(4.0)));
        def.getter("maxTouchPoints", |s, p| Ok(s.number(p.page().max_touch_points() as f64)));
        def.getter("userAgentData", |s, p| crate::navigator_extras::member(s, &p.page(), "userAgentData"));
        def.getter("geolocation", |s, p| crate::navigator_extras::member(s, &p.page(), "geolocation"));
        def.getter("permissions", |s, p| crate::navigator_extras::member(s, &p.page(), "permissions"));
        def.getter("clipboard", |s, p| crate::navigator_extras::member(s, &p.page(), "clipboard"));
        def.getter("ink", |s, p| crate::navigator_extras::member(s, &p.page(), "ink"));
        // [SecureContext, SameObject]: removed from an insecure window's Navigator (secure_context.rs).
        def.getter("keyboard", |s, p| crate::navigator_extras::member(s, &p.page(), "keyboard"));
        def.getter("virtualKeyboard", |s, p| crate::navigator_extras::member(s, &p.page(), "virtualKeyboard"));
        def.getter("windowControlsOverlay", |s, p| crate::navigator_extras::member(s, &p.page(), "windowControlsOverlay"));
        def.getter("devicePosture", |s, p| {
            let p = p.page();
            let key = viewport_identity(&p, ViewportTarget::DevicePosture);
            same_object(s, &p, key, || s.wrap::<DevicePosture>(ViewportTargetData::new(&p, ViewportTarget::DevicePosture), Some(key)))
        });
        def.getter("preferences", |s, p| crate::preferences::manager(s, &p.page()));
        def.getter("storage", |s, p| crate::storage_manager::storage(s, &p.page()));
        def.getter("storageBuckets", |s, p| crate::storage_buckets::manager(s, &p.page()));
        def.getter("serviceWorker", |s, p| crate::service_worker::container(s, &p.page()));
        def.getter("locks", |s, p| crate::web_locks::locks(s, &p.page()));
        def.getter("mediaDevices", |s, p| crate::media_devices::media_devices(s, &p.page()));
        def.getter("credentials", |s, p| crate::credentials::credentials(s, &p.page()));
        def.getter("wakeLock", |s, p| crate::wake_lock::wake_lock(s, &p.page()));
        def.getter("login", |s, p| crate::fedcm::login(s, &p.page()));
        def.getter("mediaSession", |s, p| crate::media_session::media_session(s, &p.page()));
        def.getter("audioSession", |s, p| crate::audio_session::audio_session(s, &p.page()));
        def.getter("presentation", |s, p| crate::presentation::presentation(s, &p.page()));
        def.getter("usb", |s, p| crate::usb::usb(s, &p.page()));
        def.getter("bluetooth", |s, p| crate::bluetooth::bluetooth(s, &p.page()));
        def.getter("serial", |s, p| crate::navigator_extras::member(s, &p.page(), "serial"));
        def.getter("hid", |s, p| crate::navigator_extras::member(s, &p.page(), "hid"));
        def.getter("managed", |s, p| crate::navigator_extras::member(s, &p.page(), "managed"));
        def.getter("mediaCapabilities", |s, p| crate::media_capabilities::media_capabilities(s, &p.page()));
        def.getter("connection", |s, p| crate::network_information::connection(s, &p.page()));
        // [SecureContext] (Device Memory API); removed from a non-secure window by `secure_context`.
        def.getter("deviceMemory", |s, _p| Ok(s.number(crate::network_information::device_memory())));
        def.getter("ml", |s, p| crate::webnn::ml(s, &p.page()));
        def.getter("xr", |s, p| crate::webxr::xr(s, &p.page()));
        def.getter("userActivation", |s, p| crate::user_activation::user_activation(s, &p.page()));
        def.getter("webdriver", |s, _p| Ok(s.boolean(true)));
        def.getter("doNotTrack", |s, _p| Ok(s.null()));
        def.getter("pdfViewerEnabled", |s, _p| Ok(s.boolean(false)));
        // HTML: without a PDF viewer the plugin and MIME type lists are empty ([SameObject]).
        def.getter("plugins", |s, p| {
            let p = p.page();
            let key = pyro_js::IdentityKey(p.same_object_id() | (1 << 57), 12);
            same_object(s, &p, key, || s.wrap::<PluginArray>((), Some(key)))
        });
        def.getter("mimeTypes", |s, p| {
            let p = p.page();
            let key = pyro_js::IdentityKey(p.same_object_id() | (1 << 57), 13);
            same_object(s, &p, key, || s.wrap::<MimeTypeArray>((), Some(key)))
        });
        def.getter("scheduling", |s, p| {
            let p = p.page();
            let key = pyro_js::IdentityKey(p.same_object_id() | (1 << 57), 99);
            same_object(s, &p, key, || s.wrap::<Scheduling>((), Some(key)))
        });
        def.method("javaEnabled", 0, |s, _p, _a| Ok(s.boolean(false)));
        def.getter("globalPrivacyControl", |s, _p| Ok(s.boolean(false)));
        // A promise-returning operation: a foreign receiver rejects with the TypeError instead of throwing it.
        def.promise_method("getBattery", 0, |s, p, _a| crate::battery::get_battery(s, &p.page()));
        def.promise_method("setAppBadge", 0, |s, p, a| {
            let res = set_app_badge(s, a);
            if res.is_ok() && !p.page().is_fully_active() {
                return Err(JsError::dom("InvalidStateError", "Document is not fully active."));
            }
            res
        });
        def.promise_method("clearAppBadge", 0, |s, p, _a| {
            if !p.page().is_fully_active() {
                return Err(JsError::dom("InvalidStateError", "Document is not fully active."));
            }
            resolved_undefined(s)
        });
        def.promise_method("getInstalledRelatedApps", 0, |s, p, _a| {
            if !matches!(p.page().container(), crate::page::FrameContainer::Top) {
                return Err(JsError::dom(
                    "InvalidStateError",
                    "getInstalledRelatedApps() is only supported in top-level browsing contexts.",
                ));
            }
            let arr = s.array(&[])?.value();
            let promise = s.global().get_atom("Promise")?.as_object().ok_or_else(|| JsError::Type("Promise unavailable".into()))?;
            let resolve = promise.get_atom("resolve")?.as_object().ok_or_else(|| JsError::Type("Promise.resolve unavailable".into()))?;
            resolve.call(Some(promise), &[arr])
        });
        def.promise_method("install", 0, |s, p, a| navigator_install(s, &p.page(), &a));
        def.method("canShare", 0, |s, p, a| crate::web_share::can_share(s, &p.page(), &a));
        def.promise_method("share", 0, |s, p, a| crate::web_share::share(s, &p.page(), &a));
        def.method("sendBeacon", 1, |s, p, a| {
            let p = p.page();
            a.require(1, "Navigator.sendBeacon")?;
            let url = crate::util::dom_string(a.get(0))?;
            let url = crate::html::resolve_url_utf8(&p.dom.borrow(), p.document(), &url);
            let Some(url) = pyro_net::Url::parse(&url).ok().filter(|u| matches!(u.scheme(), "http" | "https")) else {
                return Err(JsError::Type(format!("Failed to execute 'sendBeacon': invalid URL '{url}'.").into()));
            };
            Ok(s.boolean(crate::fetch::send_beacon(s, &p, url, a.get(1))?))
        });
        for name in ["registerProtocolHandler", "unregisterProtocolHandler"] {
            def.method(name, 2, |s, p, a| protocol_handler(s, &p.page(), a));
        }
        // Vibration API: `boolean vibrate(VibratePattern pattern)`, (unsigned long or sequence<unsigned long>), required.
        // A desktop has no vibration motor, so the pattern is validated and then silently ignored ("perform
        // vibration" with no hardware). Chrome answers true only once the frame has had a user activation (sticky;
        // false before any gesture, measured on Chrome 158), which is what vibration/silent-ignore.html expects
        // after its click.
        def.method("vibrate", 1, |s, p, a| {
            if a.len() == 0 {
                return Err(JsError::Type("Failed to execute 'vibrate' on 'Navigator': 1 argument required, but only 0 present.".into()));
            }
            let pattern = a.get(0);
            if pattern.is_array() {
                let items = s.sequence(pattern, "vibrate")?;
                for i in 0..items.get_atom("length")?.to_number()? as u32 {
                    items.get_index(i)?.to_number()?;
                }
            } else {
                pattern.to_number()?;
            }
            Ok(s.boolean(p.page().has_sticky_activation()))
        });
        def.method("getAutoplayPolicy", 1, |s, p, a| {
            let p = p.page();
            if a.len() == 0 {
                return Err(JsError::Type(
                    "Failed to execute 'getAutoplayPolicy' on 'Navigator': 1 argument required, but only 0 present.".into(),
                ));
            }
            let arg = a.get(0);
            if arg.is_object() {
                if let Some(n) = s.unwrap::<crate::node::Node>(arg) {
                    let dom = n.page().dom.borrow();
                    if let Ok(e) = dom.element(n.id) {
                        if e.is_html() && matches!(&*e.name.local, "audio" | "video") {
                            return Ok(s.string("allowed"));
                        }
                    }
                }
                if crate::webaudio::is_audio_context(s, &p, arg)? {
                    return Ok(s.string("allowed"));
                }
            }
            let kind = arg.to_string()?;
            if matches!(kind.as_str(), "mediaelement" | "audiocontext") {
                return Ok(s.string("allowed"));
            }
            Err(JsError::Type(format!(
                "Failed to execute 'getAutoplayPolicy' on 'Navigator': The provided value '{kind}' is not a valid enum value of type AutoplayPolicyMediaType."
            ).into()))
        });
        def.promise_method("requestMediaKeySystemAccess", 2, |s, p, a| crate::eme::request_access(s, &p.page(), a.len(), a.get(0), a.get(1)));
        def.promise_method("requestMIDIAccess", 0, |s, p, a| call_extras_method(s, &p.page(), "requestMIDIAccess", a));
        def.method("getGamepads", 0, |s, p, _a| {
            let p = p.page();
            if !p.is_fully_active() {
                return Ok(s.array(&[])?.value());
            }
            if !crate::permissions_policy::check_feature(s, &p, "gamepad") {
                return Err(JsError::dom(
                    "SecurityError",
                    "Failed to execute 'getGamepads' on 'Navigator': Access to the feature \"gamepad\" is disallowed by permissions policy.",
                ));
            }
            Ok(s.array(&[])?.value())
        });
    }
}

fn call_extras_method<'s>(
    s: &Scope<'s>,
    page: &Rc<PageDom>,
    name: &str,
    a: pyro_js::Args<'s>,
) -> JsResult<Value<'s>> {
    let func = crate::navigator_extras::member(s, page, name)?
        .as_object()
        .ok_or(JsError::ContextDestroyed)?;
    let mut args = Vec::with_capacity(a.len());
    for i in 0..a.len() {
        args.push(a.get(i));
    }
    func.call(None, &args)
}

/// HTML's normalize protocol handler parameters. This headless browser declines
/// registration requests, so a successful registration or removal needs no UI.
fn protocol_handler<'s>(s: &Scope<'s>, page: &Rc<PageDom>, args: pyro_js::Args<'s>) -> JsResult<Value<'s>> {
    args.require(2, "Navigator protocol handler")?;
    let scheme = dom_string(args.get(0))?.to_ascii_lowercase();
    let url = dom_string(args.get(1))?;
    let safelisted = matches!(
        scheme.as_str(),
        "bitcoin"
            | "ftp"
            | "ftps"
            | "geo"
            | "im"
            | "irc"
            | "ircs"
            | "magnet"
            | "mailto"
            | "matrix"
            | "mms"
            | "news"
            | "nntp"
            | "openpgp4fpr"
            | "sftp"
            | "sip"
            | "sms"
            | "smsto"
            | "ssh"
            | "tel"
            | "urn"
            | "webcal"
            | "wtai"
            | "xmpp"
            // Chromium's decentralized schemes (whatwg/html#5482, WPT protocol.tentative).
            | "cabal"
            | "dat"
            | "did"
            | "dweb"
            | "ethereum"
            | "hyper"
            | "ipfs"
            | "ipns"
            | "ssb"
    );
    let custom = scheme
        .strip_prefix("web+")
        .is_some_and(|name| !name.is_empty() && name.bytes().all(|b| b.is_ascii_lowercase()));
    if !safelisted && !custom {
        return Err(JsError::dom("SecurityError", "Unsupported protocol handler scheme."));
    }
    if !url.contains("%s") {
        return Err(JsError::dom("SyntaxError", "A protocol handler URL must contain %s."));
    }
    let resolved = crate::html::resolve_url(&page.dom.borrow(), page.document(), &url);
    let handler =
        pyro_net::Url::parse(&resolved).map_err(|_| JsError::dom("SyntaxError", "Invalid protocol handler URL."))?;
    if !matches!(handler.scheme(), "http" | "https") || handler.origin().ascii_serialization() != page.origin_key() {
        return Err(JsError::dom("SecurityError", "A protocol handler must use a same-origin HTTP(S) URL."));
    }
    Ok(s.undefined())
}

fn dialog(
    page: &PageDom,
    kind: &'static str,
    message: pyro_js::Value<'_>,
    default: Option<String>,
) -> pyro_js::JsResult<Option<crate::page::DialogAnswer>> {
    let message = if message.is_undefined() { String::new() } else { message.to_string()? };
    let Some(hooks) = page.hooks() else { return Ok(None) };
    let url = page.dom.borrow().document_data(page.document()).map(|d| d.url.to_string()).unwrap_or_default();
    Ok(hooks.javascript_dialog(kind, message, default, url))
}

fn languages(p: &PageDom) -> Vec<String> {
    let header = p
        .identity
        .borrow()
        .value
        .as_ref()
        .and_then(|v| v.accept_language.clone())
        .or_else(|| p.net.borrow().as_ref().and_then(|n| n.settings().accept_language))
        .unwrap_or_else(|| pyro_net::NetConfig::default().accept_language);
    let langs: Vec<String> = header
        .split(',')
        .map(|l| l.split(';').next().unwrap_or("").trim().to_owned())
        .filter(|l| !l.is_empty())
        .collect();
    if langs.is_empty() {
        vec!["en-US".into()]
    } else {
        langs
    }
}

pub struct Screen;
impl JsClass for Screen {
    const NAME: &'static str = "Screen";
    type Data = LivePage;
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.getter("width", |s, p| Ok(s.number(screen(&p.page()).0 as f64)));
        def.getter("height", |s, p| Ok(s.number(screen(&p.page()).1 as f64)));
        def.getter("availWidth", |s, p| Ok(s.number(screen(&p.page()).0 as f64)));
        def.getter("availHeight", |s, p| Ok(s.number(screen(&p.page()).1 as f64)));
        def.getter("availLeft", |s, _p| Ok(s.number(0.0)));
        def.getter("availTop", |s, _p| Ok(s.number(0.0)));
        def.getter("colorDepth", |s, _p| Ok(s.number(24.0)));
        def.getter("pixelDepth", |s, _p| Ok(s.number(24.0)));
        def.getter("isExtended", |s, _p| Ok(s.boolean(false)));
        def.getter("orientation", |s, p| {
            let p = p.page();
            let key = viewport_identity(&p, ViewportTarget::Orientation);
            same_object(s, &p, key, || {
                s.wrap::<ScreenOrientation>(ViewportTargetData::new(&p, ViewportTarget::Orientation), Some(key))
            })
        });
    }
}

pub struct ScreenDetailed;
impl JsClass for ScreenDetailed {
    const NAME: &'static str = "ScreenDetailed";
    type Data = LivePage;
    type Parent = Screen;
    fn define(def: &mut ClassDef<Self>) {
        def.upcast(|d: &LivePage| d);
        def.getter("availLeft", |s, _p| Ok(s.number(0.0)));
        def.getter("availTop", |s, _p| Ok(s.number(0.0)));
        def.getter("left", |s, _p| Ok(s.number(0.0)));
        def.getter("top", |s, _p| Ok(s.number(0.0)));
        def.getter("isPrimary", |s, _p| Ok(s.boolean(true)));
        def.getter("isInternal", |s, _p| Ok(s.boolean(false)));
        def.getter("devicePixelRatio", |s, p| Ok(s.number(p.page().layout().device_pixel_ratio())));
        def.getter("label", |s, _p| Ok(s.string("")));
    }
}

pub struct ScreenDetails;
impl JsClass for ScreenDetails {
    const NAME: &'static str = "ScreenDetails";
    type Data = ViewportTargetData;
    type Parent = crate::target::EventTarget;
    fn define(def: &mut ClassDef<Self>) {
        def.upcast(|d: &ViewportTargetData| &d.target);
        def.getter("screens", |s, d| {
            let p = d.page();
            if !p.is_fully_active() {
                return Ok(s.array(&[])?.value());
            }
            let screen = primary_screen_detailed(s, &p)?;
            Ok(s.array(&[screen])?.value())
        });
        def.getter("currentScreen", |s, d| {
            let p = d.page();
            if !p.is_fully_active() {
                return Ok(s.null());
            }
            primary_screen_detailed(s, &p)
        });
        def.accessor(
            "onscreenschange",
            |s, d| crate::target::event_handler(s, &d.target, "screenschange"),
            |s, d, v| crate::target::set_event_handler(s, &d.target, "screenschange", v),
        );
        def.accessor(
            "oncurrentscreenchange",
            |s, d| crate::target::event_handler(s, &d.target, "currentscreenchange"),
            |s, d, v| crate::target::set_event_handler(s, &d.target, "currentscreenchange", v),
        );
    }
}

fn primary_screen_detailed<'s>(s: &Scope<'s>, p: &Rc<PageDom>) -> JsResult<Value<'s>> {
    let key = pyro_js::IdentityKey(p.same_object_id() | (1 << 57), 7);
    same_object(s, p, key, || s.wrap::<ScreenDetailed>(LivePage(p.clone()), Some(key)))
}

fn get_screen_details<'s>(s: &Scope<'s>, page: &Rc<PageDom>) -> JsResult<Value<'s>> {
    if !crate::secure_context::secure(s, page) {
        return Err(JsError::dom("SecurityError", "getScreenDetails() requires a secure context."));
    }
    if !page.is_fully_active() {
        return Err(JsError::dom("InvalidStateError", "Document is not fully active."));
    }
    if crate::navigator_extras::permission_state(page, "window-management")
        != crate::navigator_extras::PermissionSetting::Granted
    {
        return Err(JsError::dom("NotAllowedError", "Window management permission is not granted."));
    }
    let key = viewport_identity(page, ViewportTarget::ScreenDetails);
    let details = same_object(s, page, key, || {
        s.wrap::<ScreenDetails>(ViewportTargetData::new(page, ViewportTarget::ScreenDetails), Some(key))
    })?;
    resolved_value(s, details)
}

fn window_control_unavailable<'s>(s: &Scope<'s>, page: &Rc<PageDom>) -> JsResult<Value<'s>> {
    if !crate::secure_context::secure(s, page) {
        return Err(JsError::dom("SecurityError", "Additional windowing controls require a secure context."));
    }
    Err(JsError::dom("InvalidStateError", "Additional windowing controls are only available in installed web app scope."))
}

pub struct SubApps;
impl JsClass for SubApps {
    const NAME: &'static str = "SubApps";
    type Data = LivePage;
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.promise_method("add", 1, |s, p, a| {
            a.require(1, "SubApps.add")?;
            sub_apps_gate(s, &p.page())
        });
        def.promise_method("remove", 1, |s, p, a| {
            a.require(1, "SubApps.remove")?;
            sub_apps_gate(s, &p.page())
        });
        def.promise_method("list", 0, |s, p, _a| sub_apps_gate(s, &p.page()));
    }
}

fn sub_apps_gate<'s>(s: &Scope<'s>, page: &Rc<PageDom>) -> JsResult<Value<'s>> {
    if !page.is_fully_active() {
        return Err(JsError::dom("OperationError", "The object is no longer associated to a document."));
    }
    if !matches!(page.container(), crate::page::FrameContainer::Top) {
        return Err(JsError::dom("NotSupportedError", "SubApps API is only supported in top-level browsing contexts."));
    }
    if !crate::permissions_policy::check_feature(s, page, "sub-apps") {
        return Err(JsError::dom("SecurityError", "SubApps API is disabled by permissions policy."));
    }
    Err(JsError::dom("NotSupportedError", "SubApps service is not available."))
}

/// `window.orientation` (Compatibility Standard): `screen.orientation.angle` mapped onto `[-90, 0, 90, 180]`.
fn compat_orientation(p: &PageDom) -> f64 {
    let angle = screen_orientation(p).1;
    if angle == 270.0 { -90.0 } else { angle }
}

/// The screen's orientation: an active `screen.orientation.lock()` on the
/// top-level traversable wins; next an emulated viewport orientation;
/// otherwise the screen's natural dimensions. (type, angle)
pub fn screen_orientation(p: &PageDom) -> (String, f64) {
    if let Some(top_id) = orientation_top_id(p) {
        let ctx = orientation_ctx(&p.context_services());
        if let Some(locked) = ctx.top(top_id).borrow().locked.clone() {
            return locked;
        }
    }
    natural_orientation(p)
}

fn natural_orientation(p: &PageDom) -> (String, f64) {
    if let Some(o) = p.viewport().orientation {
        return (o.kind.as_str().to_owned(), f64::from(o.angle));
    }
    let (w, h) = screen(p);
    ((if w >= h { "landscape-primary" } else { "portrait-primary" }).to_owned(), 0.0)
}

fn orientation_top_id(p: &PageDom) -> Option<u64> {
    match p.container() {
        crate::page::FrameContainer::Top => Some(p.id()),
        crate::page::FrameContainer::Detached => None,
        crate::page::FrameContainer::Frame(mut cur, _) => {
            for _ in 0..64 {
                match cur.container() {
                    crate::page::FrameContainer::Frame(parent, _) => cur = parent,
                    crate::page::FrameContainer::Detached => return None,
                    crate::page::FrameContainer::Top => return Some(cur.id()),
                }
            }
            None
        }
    }
}

fn orientation_top(p: &Rc<PageDom>) -> Option<Rc<PageDom>> {
    let mut cur = p.clone();
    for _ in 0..64 {
        match cur.container() {
            crate::page::FrameContainer::Frame(parent, _) => cur = parent,
            crate::page::FrameContainer::Detached => return None,
            crate::page::FrameContainer::Top => return Some(cur),
        }
    }
    None
}

#[derive(Default)]
struct OrientationContext {
    tops: std::cell::RefCell<rustc_hash::FxHashMap<u64, Rc<std::cell::RefCell<OrientationTopState>>>>,
}

#[derive(Default)]
struct OrientationTopState {
    locked: Option<(String, f64)>,
    pending: Option<PendingOrientationLock>,
    next_gen: u64,
    pages: Vec<std::rc::Weak<PageDom>>,
}

struct PendingOrientationLock {
    gen: u64,
    page: std::rc::Weak<PageDom>,
    realm: pyro_js::WeakRealm,
    deferred: pyro_js::Deferred,
}

impl OrientationContext {
    fn top(&self, top_id: u64) -> Rc<std::cell::RefCell<OrientationTopState>> {
        self.tops.borrow_mut().entry(top_id).or_default().clone()
    }
}

fn orientation_ctx(services: &crate::navigator_extras::ContextServices) -> Rc<OrientationContext> {
    services.ext::<OrientationContext>()
}

fn reject_orientation_deferred(
    realm: &pyro_js::WeakRealm,
    deferred: &pyro_js::Deferred,
    name: &'static str,
    message: &'static str,
) {
    let Some(realm) = realm.upgrade() else { return };
    let Ok(s) = realm.scope() else { return };
    let err = JsError::dom(name, message).to_value(&s);
    let _ = deferred.reject(&s, err);
}

fn orientation_lock_sandboxed(page: &PageDom) -> bool {
    let mut cur_container = page.container();
    for _ in 0..64 {
        let crate::page::FrameContainer::Frame(parent, frame_el) = cur_container else {
            return false;
        };
        if let Ok(Some(sandbox)) = parent.dom.borrow().get_attribute(frame_el, "sandbox") {
            if !sandbox
                .split_ascii_whitespace()
                .any(|t| t.eq_ignore_ascii_case("allow-orientation-lock"))
            {
                return true;
            }
        }
        cur_container = parent.container();
    }
    false
}

fn resolve_locked_orientation(top: &PageDom, lock: &str) -> (String, f64) {
    let nat = natural_orientation(top).0;
    let natural_landscape = nat == "landscape-primary";
    match lock {
        "portrait" | "portrait-primary" => (
            "portrait-primary".to_owned(),
            if natural_landscape { 90.0 } else { 0.0 },
        ),
        "portrait-secondary" => (
            "portrait-secondary".to_owned(),
            if natural_landscape { 270.0 } else { 180.0 },
        ),
        "landscape" | "landscape-primary" => (
            "landscape-primary".to_owned(),
            if natural_landscape { 0.0 } else { 90.0 },
        ),
        "landscape-secondary" => (
            "landscape-secondary".to_owned(),
            if natural_landscape { 180.0 } else { 270.0 },
        ),
        "natural" => natural_orientation(top),
        _ => screen_orientation(top),
    }
}

fn dispatch_orientation_change(state: &Rc<std::cell::RefCell<OrientationTopState>>) {
    let pages: Vec<Rc<PageDom>> = {
        let mut st = state.borrow_mut();
        st.pages.retain(|w| w.strong_count() > 0);
        st.pages.iter().filter_map(|w| w.upgrade()).filter(|p| p.is_fully_active()).collect()
    };
    for p in pages {
        for target in p.viewport_targets(ViewportTarget::Orientation) {
            let event = crate::event::EventCore::trusted(
                &p,
                crate::event::EventInterface::Event,
                "change",
                false,
                false,
            );
            crate::target::fire(&p, target, &event);
        }
    }
}

/// Which viewport-related event target (`PageDom::viewport_targets`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewportTarget {
    VisualViewport,
    Orientation,
    DevicePosture,
    ScreenDetails,
}

/// A realm's `visualViewport` or `screen.orientation` target, registered with
/// its page for embedder events while the wrapper lives.
pub struct ViewportTargetData {
    target: EventTargetData,
    kind: ViewportTarget,
}

impl ViewportTargetData {
    fn new(page: &Rc<PageDom>, kind: ViewportTarget) -> ViewportTargetData {
        let target = EventTargetData::new(page);
        page.viewport_targets.borrow_mut().push((kind, target.key));
        if kind == ViewportTarget::Orientation {
            if let Some(top) = orientation_top(page) {
                let ctx = orientation_ctx(&page.context_services());
                let top_state = ctx.top(top.id());
                let mut st = top_state.borrow_mut();
                if !st.pages.iter().any(|w| w.as_ptr() == Rc::as_ptr(page)) {
                    st.pages.push(Rc::downgrade(page));
                }
            }
        }
        ViewportTargetData { target, kind }
    }
    fn page(&self) -> Rc<PageDom> {
        self.target.page.active_page()
    }
}

impl Drop for ViewportTargetData {
    fn drop(&mut self) {
        let key = self.target.key;
        if let Ok(mut targets) = self.target.page.viewport_targets.try_borrow_mut() {
            targets.retain(|&(k, t)| !(k == self.kind && t == key));
        }
        if self.kind == ViewportTarget::Orientation {
            if let Some(top) = orientation_top(&self.target.page) {
                let ctx = orientation_ctx(&self.target.page.context_services());
                let top_state = ctx.top(top.id());
                let pending = {
                    let mut st = top_state.borrow_mut();
                    let matches = st
                        .pending
                        .as_ref()
                        .is_some_and(|p| p.page.as_ptr() == Rc::as_ptr(&self.target.page));
                    if matches { st.pending.take() } else { None }
                };
                if let Some(p) = pending {
                    reject_orientation_deferred(
                        &p.realm,
                        &p.deferred,
                        "AbortError",
                        "Screen orientation lock was aborted because its document was unloaded.",
                    );
                }
            }
        }
    }
}

fn viewport_identity(page: &PageDom, kind: ViewportTarget) -> pyro_js::IdentityKey {
    let slot = match kind {
        ViewportTarget::VisualViewport => 3,
        ViewportTarget::Orientation => 4,
        ViewportTarget::DevicePosture => 5,
        ViewportTarget::ScreenDetails => 6,
    };
    pyro_js::IdentityKey(page.same_object_id() | (1 << 57), slot)
}

/// This realm's wrapper of viewport target `key`, if it is one.
pub(crate) fn viewport_target_object<'s>(
    s: &Scope<'s>,
    page: &PageDom,
    key: pyro_dom::events::TargetKey,
) -> Option<pyro_js::Object<'s>> {
    let kind = page.viewport_targets.borrow().iter().find(|(_, t)| *t == key).map(|(k, _)| *k)?;
    let object = s.lookup_identity(viewport_identity(page, kind))?;
    let owns = match kind {
        ViewportTarget::VisualViewport => s.unwrap::<VisualViewport>(object.value()).map(|d| d.target.key),
        ViewportTarget::Orientation => s.unwrap::<ScreenOrientation>(object.value()).map(|d| d.target.key),
        ViewportTarget::DevicePosture => s.unwrap::<DevicePosture>(object.value()).map(|d| d.target.key),
        ViewportTarget::ScreenDetails => s.unwrap::<ScreenDetails>(object.value()).map(|d| d.target.key),
    };
    (owns == Some(key)).then_some(object)
}

pub(crate) fn abort_orientation_lock(page: &Rc<PageDom>) {
    let Some(top) = orientation_top(page) else { return };
    let ctx = orientation_ctx(&page.context_services());
    let top_state = ctx.top(top.id());
    let pending = {
        let mut st = top_state.borrow_mut();
        let matches = st
            .pending
            .as_ref()
            .is_some_and(|p| p.page.as_ptr() == Rc::as_ptr(page));
        if matches { st.pending.take() } else { None }
    };
    if let Some(p) = pending {
        reject_orientation_deferred(
            &p.realm,
            &p.deferred,
            "AbortError",
            "Screen orientation lock was aborted because its document was unloaded.",
        );
    }
}

/// `screen.orientation` (ScreenOrientation): an EventTarget whose `change`
/// fires when its `type` or `angle` changes (an emulated orientation, a
/// `lock()`/`unlock()` transition, or the screen size unless overridden).
pub struct ScreenOrientation;
impl JsClass for ScreenOrientation {
    const NAME: &'static str = "ScreenOrientation";
    type Data = ViewportTargetData;
    type Parent = crate::target::EventTarget;
    fn define(def: &mut ClassDef<Self>) {
        def.upcast(|d: &ViewportTargetData| &d.target);
        def.getter("type", |s, d| Ok(s.string(&screen_orientation(&d.page()).0)));
        def.getter("angle", |s, d| Ok(s.number(screen_orientation(&d.page()).1)));
        def.promise_method("lock", 1, |s, d, a| {
            if a.len() == 0 {
                return Err(JsError::Type("Failed to execute 'lock' on 'ScreenOrientation': 1 argument required, but only 0 present.".into()));
            }
            let orientation = dom_string(a.get(0))?;
            if !matches!(
                orientation.as_str(),
                "any" | "natural" | "landscape" | "portrait" | "portrait-primary" | "portrait-secondary" | "landscape-primary" | "landscape-secondary"
            ) {
                return Err(JsError::Type(format!("Failed to execute 'lock' on 'ScreenOrientation': The provided value '{orientation}' is not a valid enum value of type OrientationLockType.").into()));
            }
            let page = d.page();
            crate::lifecycle::defer_until_activated(s, &page, move |s, page| {
                if !page.is_fully_active() {
                    return Err(JsError::dom("InvalidStateError", "The object is in an invalid state."));
                }
                if page.is_hidden() {
                    return Err(JsError::dom("SecurityError", "Cannot lock orientation of a hidden document."));
                }
                if orientation_lock_sandboxed(page) {
                    return Err(JsError::dom("SecurityError", "The document is sandboxed and lacks the 'allow-orientation-lock' flag."));
                }
                let Some(top) = orientation_top(page) else {
                    return Err(JsError::dom("InvalidStateError", "The object is in an invalid state."));
                };
                let ctx = orientation_ctx(&page.context_services());
                let top_state = ctx.top(top.id());
                let prev = {
                    let mut st = top_state.borrow_mut();
                    st.pending.take()
                };
                if let Some(p) = prev {
                    reject_orientation_deferred(
                        &p.realm,
                        &p.deferred,
                        "AbortError",
                        "A new orientation lock request replaced this request.",
                    );
                }
                let deferred = s.deferred()?;
                let promise = deferred.promise.get(s);
                let gen = {
                    let mut st = top_state.borrow_mut();
                    st.next_gen += 1;
                    let g = st.next_gen;
                    st.pending = Some(PendingOrientationLock {
                        gen: g,
                        page: Rc::downgrade(page),
                        realm: s.realm().downgrade(),
                        deferred,
                    });
                    g
                };
                let page_weak = Rc::downgrade(page);
                let top_weak = Rc::downgrade(&top);
                let top_state_weak = Rc::downgrade(&top_state);
                let fs_exited = Rc::new(std::cell::Cell::new(false));
                let fs_exited_micro = Rc::clone(&fs_exited);
                let top_micro = Rc::downgrade(&top);
                let was_exiting_at_call = top.fullscreen_exit_pending.get();
                // Capture `document.exitFullscreen()` queued in the same script turn (before any
                // rAF cleanup timer from a prior test fires, ignoring an exit already pending from
                // an earlier test's cleanup rAF).
                let _ = s.then(
                    s.undefined(),
                    move |_, _| {
                        if !was_exiting_at_call {
                            if let Some(top) = top_micro.upgrade() {
                                if top.fullscreen_exit_pending.get() {
                                    fs_exited_micro.set(true);
                                }
                            }
                        }
                    },
                    |_, _| {},
                );
                let orientation = orientation.clone();
                let finish = Box::new(move || {
                    let Some(top_state) = top_state_weak.upgrade() else { return };
                    let pending = {
                        let mut st = top_state.borrow_mut();
                        if st.pending.as_ref().is_none_or(|p| p.gen != gen) {
                            return;
                        }
                        st.pending.take()
                    };
                    let Some(pending) = pending else { return };
                    let Some(page) = page_weak.upgrade() else {
                        reject_orientation_deferred(&pending.realm, &pending.deferred, "AbortError", "Document was unloaded.");
                        return;
                    };
                    if !page.is_fully_active() || page.in_unload() {
                        reject_orientation_deferred(&pending.realm, &pending.deferred, "AbortError", "Document is no longer active.");
                        return;
                    }
                    if page.is_hidden() {
                        reject_orientation_deferred(&pending.realm, &pending.deferred, "SecurityError", "Document became hidden.");
                        return;
                    }
                    let Some(top) = top_weak.upgrade() else { return };
                    if fs_exited.get() {
                        reject_orientation_deferred(
                            &pending.realm,
                            &pending.deferred,
                            "SecurityError",
                            "Fullscreen is not active.",
                        );
                        return;
                    }
                    let old = screen_orientation(&top);
                    let next = resolve_locked_orientation(&top, &orientation);
                    top_state.borrow_mut().locked = Some(next.clone());
                    if next != old {
                        dispatch_orientation_change(&top_state);
                    }
                    if let Some(realm) = pending.realm.upgrade() {
                        if let Ok(s) = realm.scope() {
                            let _ = pending.deferred.resolve(&s, s.undefined());
                        }
                    }
                });
                // Defer one extra turn so synchronous navigation (`location.href = ...`)
                // queued in the same script turn takes effect first.
                let top_hop = Rc::downgrade(&top);
                top.post_task(Box::new(move || {
                    if let Some(top) = top_hop.upgrade() {
                        top.post_task(finish);
                    }
                }));
                Ok(promise)
            })
        });
        def.method("unlock", 0, |s, d, _a| {
            let page = d.page();
            if !page.is_fully_active() {
                return Err(JsError::dom("InvalidStateError", "The object is in an invalid state."));
            }
            if page.is_hidden() {
                return Err(JsError::dom("SecurityError", "Cannot unlock orientation of a hidden document."));
            }
            if orientation_lock_sandboxed(&page) {
                return Err(JsError::dom("SecurityError", "The document is sandboxed and lacks the 'allow-orientation-lock' flag."));
            }
            if let Some(top) = orientation_top(&page) {
                let ctx = orientation_ctx(&page.context_services());
                let top_state = ctx.top(top.id());
                let old = screen_orientation(&top);
                let prev = {
                    let mut st = top_state.borrow_mut();
                    st.locked = None;
                    st.pending.take()
                };
                if let Some(p) = prev {
                    reject_orientation_deferred(
                        &p.realm,
                        &p.deferred,
                        "AbortError",
                        "Screen orientation was unlocked.",
                    );
                }
                if screen_orientation(&top) != old {
                    let top_state_weak = Rc::downgrade(&top_state);
                    top.post_task(Box::new(move || {
                        if let Some(st) = top_state_weak.upgrade() {
                            dispatch_orientation_change(&st);
                        }
                    }));
                }
            }
            Ok(s.undefined())
        });
        def.accessor(
            "onchange",
            |s, d| crate::target::event_handler(s, &d.target, "change"),
            |s, d, v| crate::target::set_event_handler(s, &d.target, "change", v),
        );
    }
}

/// The device's posture, as the Device Posture automation sets it (`Emulation.setDevicePostureOverride`; a
/// desktop device is `continuous` until then).
pub fn device_posture(p: &PageDom) -> &'static str {
    if p.device_viewport().device_posture_folded {
        "folded"
    } else {
        "continuous"
    }
}

/// `navigator.devicePosture` (https://w3c.github.io/device-posture/): an EventTarget whose `type` is the device's
/// posture, live, and whose `change` fires when the embedder changes it (`Browser::set_viewport`). A
/// `[SecureContext]` interface: removed from insecure windows (`crate::secure_context`).
pub struct DevicePosture;
impl JsClass for DevicePosture {
    const NAME: &'static str = "DevicePosture";
    type Data = ViewportTargetData;
    type Parent = crate::target::EventTarget;
    fn define(def: &mut ClassDef<Self>) {
        def.upcast(|d: &ViewportTargetData| &d.target);
        def.getter("type", |s, d| Ok(s.string(device_posture(&d.page()))));
        def.accessor(
            "onchange",
            |s, d| crate::target::event_handler(s, &d.target, "change"),
            |s, d, v| crate::target::set_event_handler(s, &d.target, "change", v),
        );
    }
}

/// `window.visualViewport`: there is no pinch zoom, so the visual viewport is
/// the layout viewport (headless Chromium hides scrollbars), or under mobile
/// emulation the device at the page scale (`width`, `height`, `scale`; a
/// page without `<meta name="viewport">` is 980 px at 390/980 on a 390 px
/// phone). react-aria bounds popover max-height by `offsetTop + height`;
/// without this object every popover got `max-height: 0`. An EventTarget:
/// the embedder fires `resize` when the viewport size or scale changes
/// (react-aria tracks the virtual keyboard with it). With no pinch zoom the
/// visual viewport never moves within the layout viewport, so
/// `scroll`/`scrollend` never fire.
pub struct VisualViewport;
impl JsClass for VisualViewport {
    const NAME: &'static str = "VisualViewport";
    type Data = ViewportTargetData;
    type Parent = crate::target::EventTarget;
    fn define(def: &mut ClassDef<Self>) {
        def.upcast(|d: &ViewportTargetData| &d.target);
        def.getter("width", |s, d| Ok(s.number(visual_viewport(&d.page()).0)));
        def.getter("height", |s, d| Ok(s.number(visual_viewport(&d.page()).1)));
        def.getter("offsetLeft", |s, _d| Ok(s.number(0.0)));
        def.getter("offsetTop", |s, _d| Ok(s.number(0.0)));
        def.getter("pageLeft", |s, d| Ok(s.number(d.page().layout.borrow().scroll_x() as f64)));
        def.getter("pageTop", |s, d| Ok(s.number(d.page().layout.borrow().scroll_y() as f64)));
        def.getter("scale", |s, d| Ok(s.number(visual_viewport(&d.page()).2)));
        def.accessor(
            "onresize",
            |s, d| crate::target::event_handler(s, &d.target, "resize"),
            |s, d, v| crate::target::set_event_handler(s, &d.target, "resize", v),
        );
        def.accessor(
            "onscroll",
            |s, d| crate::target::event_handler(s, &d.target, "scroll"),
            |s, d, v| crate::target::set_event_handler(s, &d.target, "scroll", v),
        );
        def.accessor(
            "onscrollend",
            |s, d| crate::target::event_handler(s, &d.target, "scrollend"),
            |s, d, v| crate::target::set_event_handler(s, &d.target, "scrollend", v),
        );
    }
}

fn screen(p: &PageDom) -> (u32, u32) {
    // CSSOM View "Screen" (`width`/`height`/`availWidth`/`availHeight`): 0 for a Window with no
    // browsing context (its frame was removed), as Chrome answers (WPT screen-detached-frame).
    if !p.is_fully_active() {
        return (0, 0);
    }
    let v = p.device_viewport();
    (v.screen_width.unwrap_or(v.width), v.screen_height.unwrap_or(v.height))
}

/// `innerWidth`/`innerHeight`: the layout viewport, or under mobile
/// emulation the frame, which the document's width can widen (laid out
/// first, as Chrome does).
fn window_size(p: &PageDom) -> (u32, u32) {
    p.sync_mobile_layout();
    p.layout().window_size()
}

/// `visualViewport`'s width, height and scale (see [`VisualViewport`]).
fn visual_viewport(p: &PageDom) -> (f64, f64, f64) {
    p.sync_mobile_layout();
    // The size excludes classic scrollbars: laid out first, noting a change for `resize`.
    p.note_visual_viewport();
    p.layout().visual_viewport()
}

/// Replaces the lazy `CSS` accessor with the namespace's own data property
/// (writable, configurable, not enumerable, as WebIDL defines a namespace).
fn css_namespace_property<'s>(s: &Scope<'s>, page: &crate::page::PageDom, value: Value<'s>) -> JsResult<()> {
    let define = page
        .define_properties
        .borrow()
        .get(&s.realm_id())
        .map(|p| p.get(s))
        .or_else(|| {
            s.global()
                .get_atom("Object")
                .ok()
                .and_then(|o| o.as_object())
                .and_then(|o| o.get_atom("defineProperty").ok())
        });
    let define = define.and_then(|v| v.as_object()).ok_or_else(|| JsError::type_error("CSS is unavailable"))?;
    let desc = s.object();
    desc.set_atom("value", value)?;
    desc.set_atom("writable", s.boolean(true))?;
    desc.set_atom("enumerable", s.boolean(false))?;
    desc.set_atom("configurable", s.boolean(true))?;
    define.call(None, &[s.global().value(), s.string("CSS"), desc.value()])?;
    Ok(())
}

/// `CSS` namespace object (supports/escape/registerProperty).
pub fn css_namespace<'s>(s: &Scope<'s>) -> JsResult<Value<'s>> {
    let o = s.object();
    let supports = s.function("supports", |s, _this, a| {
        if a.len() == 0 {
            return Err(JsError::type_error(
                "Failed to execute 'supports' on 'CSS': 1 argument required, but only 0 present.",
            ));
        }
        if a.len() >= 2 {
            let property = dom_string(a.get(0))?;
            let value = dom_string(a.get(1))?;
            return Ok(s.boolean(pyro_dom::stylo::supports_declaration(&property, &value)));
        }
        let text = dom_string(a.get(0))?;
        Ok(s.boolean(pyro_dom::stylo::supports_condition(&text)))
    })?;
    s.set_function_length(supports, 1)?;
    o.set_atom("supports", supports.value())?;
    let escape = s.function("escape", |s, _this, a| {
        a.require(1, "CSS.escape")?;
        let input = a.get(0).to_js_string()?;
        let units = input.utf16();
        let mut escaped = Vec::with_capacity(units.len());
        for (index, &unit) in units.iter().enumerate() {
            match unit {
                0 => escaped.push(0xfffd),
                1..=31 | 127 => escaped.extend(format!("\\{unit:x} ").encode_utf16()),
                48..=57 if index == 0 || (index == 1 && units[0] == 45) => {
                    escaped.extend(format!("\\{unit:x} ").encode_utf16());
                },
                45 if units.len() == 1 => escaped.extend([92, unit]),
                45 | 48..=57 | 65..=90 | 95 | 97..=122 | 128.. => escaped.push(unit),
                _ => escaped.extend([92, unit]),
            }
        }
        Ok(s.string_utf16(&escaped))
    })?;
    o.set_atom("escape", escape.value())?;
    // escape(CSSOMString ident): length 1.
    let define = s.global().get_atom("Object")?.as_object().expect("Object").get_atom("defineProperty")?;
    let tag = s.global().get_atom("Symbol")?.as_object().expect("Symbol").get_atom("toStringTag")?;
    let tag_descriptor = s.object();
    tag_descriptor.set_atom("value", s.string("CSS"))?;
    tag_descriptor.set_atom("configurable", s.boolean(true))?;
    define.as_object().expect("Object.defineProperty").call(None, &[o.value(), tag, tag_descriptor.value()])?;
    let descriptor = s.object();
    descriptor.set_atom("value", s.number(1.0))?;
    let define_fn = define.as_object().expect("Object.defineProperty");
    define_fn.call(None, &[supports.value(), s.string("length"), descriptor.value()])?;
    define_fn.call(None, &[escape.value(), s.string("length"), descriptor.value()])?;
    let register = s.function("registerProperty", |s, _this, a| {
        let page = crate::target::page_of(s)?;
        let def = a.get(0);
        let def = if def.is_undefined() || def.is_null() { None } else { Some(def) };
        let def = match def {
            Some(v) => Some(v.as_object().ok_or_else(|| {
                JsError::type_error(
                    "Failed to execute 'registerProperty' on 'CSS': The provided value is not of type 'PropertyDefinition'.",
                )
            })?),
            None => None,
        };
        // PropertyDefinition members, in WebIDL dictionary order.
        let member = |k: &str| def.map_or(Ok(s.undefined()), |d| d.get(k));
        let inherits = member("inherits")?;
        if inherits.is_undefined() {
            return Err(JsError::type_error(
                "Failed to execute 'registerProperty' on 'CSS': required member inherits is undefined.",
            ));
        }
        let inherits = inherits.to_bool();
        let initial = member("initialValue")?;
        let initial = if initial.is_undefined() { None } else { Some(dom_string(initial)?) };
        let name = member("name")?;
        if name.is_undefined() {
            return Err(JsError::type_error(
                "Failed to execute 'registerProperty' on 'CSS': required member name is undefined.",
            ));
        }
        let name = dom_string(name)?;
        let syntax = member("syntax")?;
        let syntax = if syntax.is_undefined() { "*".to_owned() } else { dom_string(syntax)? };
        let initial_value = pyro_dom::stylo::validate_property_registration(&name, &syntax, initial.as_deref())
            .map_err(|message| JsError::dom("SyntaxError", message))?;
        let property = pyro_dom::style::RegisteredProperty { name, syntax, inherits, initial_value };
        let fresh = page.layout.borrow_mut().style_mut().register_property(property);
        if !fresh {
            return Err(JsError::dom("InvalidModificationError", "The name provided has already been registered."));
        }
        Ok(s.undefined())
    })?;
    // registerProperty(PropertyDefinition definition): length 1.
    let length = s.object();
    length.set_atom("value", s.number(1.0))?;
    define.as_object().expect("Object.defineProperty").call(None, &[register.value(), s.string("length"), length.value()])?;
    o.set_atom("registerProperty", register.value())?;
    let page = crate::target::page_of(s)?;
    o.set_atom("highlights", crate::highlights::member(s, &page, "highlights")?)?;
    // CSS Images 4 § 2.4: `CSS.elementSources` (maplike<CSSOMString, Element>).
    let element_sources = s.eval("(new Map())", Some("css-element-sources.js"), 1)?;
    o.set_atom("elementSources", element_sources)?;
    // CSS Painting API: `paintWorklet`.
    if let Some(worklet) = crate::paint_worklet::paint_worklet(s, &page)? {
        o.set_atom("paintWorklet", worklet)?;
    }
    // CSS Layout API: `layoutWorklet` ([SecureContext]).
    if let Some(worklet) = crate::layout_worklet::layout_worklet(s, &page)? {
        o.set_atom("layoutWorklet", worklet)?;
    }
    // CSS Animation Worklet API: `animationWorklet` ([SecureContext]).
    if let Some(worklet) = crate::animation_worklet::animation_worklet(s, &page)? {
        o.set_atom("animationWorklet", worklet)?;
    }
    Ok(o.value())
}

/// `FencedFrameConfig` (Fenced Frames stub; non-constructible).
pub struct FencedFrameConfig;
impl JsClass for FencedFrameConfig {
    const NAME: &'static str = "FencedFrameConfig";
    type Data = ();
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(0, |_, _, _| Err(JsError::Type("Illegal constructor".into())));
    }
}

/// `Fence` (`window.fence` interface stub; non-constructible).
pub struct Fence;
impl JsClass for Fence {
    const NAME: &'static str = "Fence";
    type Data = ();
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(0, |_, _, _| Err(JsError::Type("Illegal constructor".into())));
        def.method("reportEvent", 1, |s, _, _| Ok(s.undefined()));
        def.method("setReportEventDataForAutomaticBeacons", 1, |s, _, _| Ok(s.undefined()));
        def.method("getNestedConfigs", 0, |s, _, _| Ok(s.array(&[])?.value()));
    }
}

/// `PersistentWidgetOpener` (`window.persistentWidgetOpener` interface; non-constructible).
pub struct PersistentWidgetOpener;
impl JsClass for PersistentWidgetOpener {
    const NAME: &'static str = "PersistentWidgetOpener";
    type Data = crate::target::EventTargetData;
    type Parent = crate::target::EventTarget;
    fn define(def: &mut ClassDef<Self>) {
        def.upcast(|d: &crate::target::EventTargetData| d);
        def.constructor(0, |_, _, _| Err(JsError::Type("Illegal constructor".into())));
        def.method("postMessage", 1, |s, _, a| {
            a.require(1, "PersistentWidgetOpener.postMessage")?;
            Ok(s.undefined())
        });
    }
}

/// `window.external` (HTML obsolete `External`): its search provider methods do nothing.
pub struct External;
impl JsClass for External {
    const NAME: &'static str = "External";
    type Data = ();
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.method("AddSearchProvider", 0, |s, _d, _a| Ok(s.undefined()));
        def.method("IsSearchProviderInstalled", 0, |s, _d, _a| Ok(s.undefined()));
    }
}

/// `window.external`, [SameObject].
pub fn external<'s>(s: &Scope<'s>, page: &Rc<PageDom>) -> JsResult<Value<'s>> {
    let key = pyro_js::IdentityKey(page.same_object_id() | (1 << 57), 14);
    same_object(s, page, key, || s.wrap::<External>((), Some(key)))
}

/// `navigator.plugins`: always empty (no PDF viewer).
pub struct Scheduling;
impl JsClass for Scheduling {
    const NAME: &'static str = "Scheduling";
    type Parent = NoParent;
    type Data = ();
    fn define(def: &mut ClassDef<Self>) {
        def.method("isInputPending", 0, |s, _d, a| {
            let opt = a.get(0);
            if !opt.is_nullish() {
                let Some(obj) = opt.as_object() else {
                    return Err(JsError::Type(
                        "Failed to execute 'isInputPending' on 'Scheduling': parameter 1 is not of type 'IsInputPendingOptions'.".into(),
                    ));
                };
                let _ = obj.get_atom("includeContinuous")?.to_bool();
            }
            Ok(s.boolean(false))
        });
    }
}

pub struct PluginArray;
impl JsClass for PluginArray {
    const NAME: &'static str = "PluginArray";
    type Data = ();
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.getter("length", |s, _d| Ok(s.number(0.0)));
        def.method("item", 1, |s, _d, a| {
            a.require(1, "PluginArray.item")?;
            Ok(s.null())
        });
        def.method("namedItem", 1, |s, _d, a| {
            a.require(1, "PluginArray.namedItem")?;
            Ok(s.null())
        });
        def.method("refresh", 0, |s, _d, _a| Ok(s.undefined()));
    }
}

/// `navigator.mimeTypes`: always empty (no PDF viewer).
pub struct MimeTypeArray;
impl JsClass for MimeTypeArray {
    const NAME: &'static str = "MimeTypeArray";
    type Data = ();
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.getter("length", |s, _d| Ok(s.number(0.0)));
        def.method("item", 1, |s, _d, a| {
            a.require(1, "MimeTypeArray.item")?;
            Ok(s.null())
        });
        def.method("namedItem", 1, |s, _d, a| {
            a.require(1, "MimeTypeArray.namedItem")?;
            Ok(s.null())
        });
    }
}

pub struct Plugin;
impl JsClass for Plugin {
    const NAME: &'static str = "Plugin";
    type Data = ();
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.getter("name", |s, _d| Ok(s.string("")));
        def.getter("description", |s, _d| Ok(s.string("")));
        def.getter("filename", |s, _d| Ok(s.string("")));
        def.getter("length", |s, _d| Ok(s.number(0.0)));
        def.method("item", 1, |s, _d, a| {
            a.require(1, "Plugin.item")?;
            Ok(s.null())
        });
        def.method("namedItem", 1, |s, _d, a| {
            a.require(1, "Plugin.namedItem")?;
            Ok(s.null())
        });
    }
}

pub struct MimeType;
impl JsClass for MimeType {
    const NAME: &'static str = "MimeType";
    type Data = ();
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.getter("type", |s, _d| Ok(s.string("")));
        def.getter("description", |s, _d| Ok(s.string("")));
        def.getter("suffixes", |s, _d| Ok(s.string("")));
        def.getter("enabledPlugin", |s, _d| Ok(s.null()));
    }
}

struct BarProp;
impl JsClass for BarProp {
    const NAME: &'static str = "BarProp";
    type Data = std::cell::RefCell<std::rc::Weak<PageDom>>;
    type Parent = NoParent;

    fn define(def: &mut ClassDef<Self>) {
        def.getter("visible", |s, page| {
            Ok(s.boolean(page.borrow().upgrade().is_some_and(|p| p.bars_visible())))
        });
    }
}

fn bar_prop<'s>(s: &Scope<'s>, page: &Rc<PageDom>, slot: u64) -> JsResult<Value<'s>> {
    // HTML: BarProp objects are tied to the Window (same realm across initial about:blank reuse).
    let key = pyro_js::IdentityKey(u64::from(s.realm().id().0) | (1 << 58), slot);
    if let Some(existing) = s.lookup_identity(key) {
        if let Some(cell) = s.unwrap::<BarProp>(existing.value()) {
            *cell.borrow_mut() = Rc::downgrade(page);
        }
        return Ok(existing.value());
    }
    let obj = s.wrap::<BarProp>(std::cell::RefCell::new(Rc::downgrade(page)), Some(key))?;
    if let Some(slot_entry) = page.bar_props.borrow_mut().get_mut((slot.saturating_sub(5)) as usize) {
        *slot_entry = Some(pyro_js::Persistent::new(s, obj.value()));
    }
    Ok(obj.value())
}

pub(crate) fn register(engine: &pyro_js::Engine) {
    engine.register::<BarProp>();
    engine.register::<Navigator>();
    engine.register::<PluginArray>();
    engine.register::<Plugin>();
    engine.register::<External>();
    engine.register::<FencedFrameConfig>();
    engine.register::<Fence>();
    engine.register::<PersistentWidgetOpener>();
    engine.register::<MimeTypeArray>();
    engine.register::<MimeType>();
    engine.register::<crate::user_activation::UserActivation>();
    engine.register::<Scheduling>();
    engine.register::<Screen>();
    engine.register::<ScreenDetailed>();
    engine.register::<ScreenDetails>();
    engine.register::<SubApps>();
    engine.register::<VisualViewport>();
    engine.register::<ScreenOrientation>();
    engine.register::<DevicePosture>();
    engine.register::<crate::audio_session::AudioSession>();
    crate::gamepad::register(engine);
}

/// Bottom-most non-native JS stack frame URL (without query, fragment, or `:line:col`).
pub(crate) fn bottom_js_stack_url(stack: &str) -> Option<&str> {
    let line = stack
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty() && !l.contains("[native code]"))?;
    let loc = line.split_once('@').map_or(line, |(_, loc)| loc);
    let (rest, _) = loc.rsplit_once(':')?;
    let (u, _) = rest.rsplit_once(':')?;
    Some(u.split(['#', '?']).next().unwrap_or_default())
}

/// `window.open(url, target, features)`. A new browsing context opens as a
/// popup page in the same browser context (the CDP layer announces it with
/// its opener). With `noopener`/`noreferrer` it returns null, as browsers do;
/// otherwise it returns this realm's [`crate::popup::PopupWindow`] for the
/// popup (see that module for what it reaches). A named popup this document
/// opened earlier and still open is reused: the same object comes back and
/// the popup navigates to `url` unless it is empty. An existing frame of the
/// page that the name chooses (`_parent`, `_top`, a frame's target name; the
/// embedder's `target_window` hook) comes back the same way. The popup's
/// session storage is copied from this document's now. `_self` navigates this
/// document.
pub(crate) fn window_open<'s>(s: &Scope<'s>, page: &Rc<PageDom>, a: &pyro_js::Args<'s>) -> JsResult<Value<'s>> {
    let url = crate::util::opt_dom_string(a.get(0))?.unwrap_or_default();
    let target = crate::util::opt_dom_string(a.get(1))?.filter(|t| !t.is_empty()).unwrap_or_else(|| "_blank".into());
    let features = crate::window_features::WindowFeatures::parse(&crate::util::opt_dom_string(a.get(2))?.unwrap_or_default());
    let no_opener = features.noopener;
    let url_given = !url.is_empty();
    let mut entry_page = pyro_js::entry_realm()
        .and_then(|realm| realm.scope().ok().and_then(|scope| crate::target::page_of(&scope).ok()))
        .unwrap_or_else(|| page.clone());
    if !Rc::ptr_eq(&entry_page, page) {
        let stack = s.current_stack().ok();
        let bottom_url = stack.as_deref().and_then(bottom_js_stack_url);
        if let Some(u) = bottom_url {
            if !u.is_empty() && !u.starts_with("about:") && !entry_page.matches_script_url_base(u) {
                entry_page = page.clone();
            }
        }
    }
    let url = if url.is_empty() {
        "about:blank".to_owned()
    } else {
        // HTML "window open steps": parse `url` relative to the entry settings object.
        let dom = entry_page.dom.borrow();
        let url = crate::html::resolve_url(&dom, entry_page.document(), &url);
        if pyro_net::Url::parse(&url).is_err() {
            return Err(JsError::dom("SyntaxError", format!("'{url}' is not a valid URL.")));
        }
        url
    };
    if pyro_net::Url::parse(&url).is_err() {
        return Err(JsError::dom("SyntaxError", format!("'{url}' is not a valid URL.")));
    }
    let lower = target.to_ascii_lowercase();
    let same_context = matches!(lower.as_str(), "_self" | "_top" | "_parent");
    let named = !same_context && lower != "_blank";
    // Cross-Origin-Opener-Policy: a window a frame of another origin than its top-level `same-origin`
    // document creates has no opener and no name (`PageHooks::coop_forces_noopener`).
    // A credentialless frame's popups have no opener either (HTML "credentialless": `noopener`).
    // A blob URL of another top-level site's storage partition opens its window `noopener` too (storage
    // partitioning of blob URLs).
    let coop_noopener = !same_context
        && (page.is_credentialless()
            || page.hooks().is_some_and(|h| h.coop_forces_noopener())
            || page.blob_navigation_forces_noopener(&url));
    // An existing frame of this page the name chooses (`_parent`, `_top`, a frame's target
    // name): it navigates when there is a URL, and window.open returns its WindowProxy.
    if lower == "_parent" || lower == "_top" || (named && !no_opener) {
        if let Some(window) = page.hooks().and_then(|h| h.target_window(s, &target)) {
            if url_given {
                page.navigate(crate::page::NavigationRequest {
                    url,
                    target: Some(target.clone()),
                    method: "GET".into(),
                    body: None,
                    content_type: None,
                    opener: false,
                    popup: None,
                    window_features: features,
                    referrer_policy: features.noreferrer.then_some(pyro_net::ReferrerPolicy::NoReferrer),
                    source: None,
                    form_entries: None,
                    replace: false,
                    user_initiated: false,
                    creator_base_url: None,
                });
            }
            return Ok(window);
        }
    }
    if named && !no_opener {
        if let Some((owner, popup)) = crate::popup::find_named_popup(page, &target) {
            // Connection-Allowlist: a refused URL leaves the popup where it is.
            if url_given && !crate::csp::allowlist_refuses_navigation(page, &url) {
                popup.note_navigator(page, &url);
                owner.popup_command(popup.clone(), crate::popup::PopupCommand::OpenNamed {
                    url,
                    referrer: entry_page.client_referrer().map(Into::into),
                    policy: entry_page.referrer_policy(),
                    initiator: entry_page.navigation_initiator_origin(),
                });
            }
            return crate::popup::wrap_popup(s, page, &popup);
        }
    }
    // HTML "the rules for choosing a navigable": a document with the sandboxed auxiliary
    // navigation browsing context flag (a sandbox without `allow-popups`) gets no new window,
    // and window.open returns null. An existing frame the name chooses was handled above (with
    // noopener, by the embedder's navigate lookup, which window.open answers with null); without
    // the embedder's hook the navigation is still asked for (the embedder looks the name up first
    // and blocks only a new window), without a popup ticket.
    if !same_context
        && (page.is_prerendering()
            || entry_page.is_prerendering()
            || page.ignore_opens_during_unload()
            || entry_page.ignore_opens_during_unload()
            || page
                .hooks()
                .is_some_and(|h| h.browsing_context_group_pages().iter().any(|p| p.ignore_opens_during_unload())))
    {
        return Ok(s.null());
    }
    let sandboxed = !same_context && page.popups_sandboxed();
    let (ticket, popup) = if same_context || no_opener || coop_noopener || sandboxed {
        (None, None)
    } else {
        let name = if named { target.clone() } else { String::new() };
        let (ticket, popup) = crate::popup::PopupTicket::new(name, copy_session_storage(s, page));
        let is_about_blank = url.eq_ignore_ascii_case("about:blank")
            || url.get(..12).is_some_and(|p| p.eq_ignore_ascii_case("about:blank?") || p.eq_ignore_ascii_case("about:blank#"));
        if url_given && is_about_blank {
            ticket.note_explicit_blank();
        }
        page.note_kept_opener_popup();
        (Some(ticket), Some(popup))
    };
    let opener = ticket.is_some();
    let creator_base_url = (!Rc::ptr_eq(&entry_page, page))
        .then(|| {
            entry_page
                .dom
                .borrow()
                .document_base_url(entry_page.document())
                .ok()
                .map(str::to_owned)
        })
        .flatten();
    let nav_source = if same_context { page } else { &entry_page };
    nav_source.navigate(crate::page::NavigationRequest {
        url,
        target: Some(target.clone()),
        method: "GET".into(),
        body: None,
        content_type: None,
        opener,
        popup: ticket,
        // The `noreferrer` feature: no referrer (the others: the document's policy).
        window_features: features,
        referrer_policy: features.noreferrer.then_some(pyro_net::ReferrerPolicy::NoReferrer),
        source: None,
        form_entries: None,
        replace: false,
        user_initiated: false,
        creator_base_url,
    });
    if sandboxed {
        return Ok(s.null());
    }
    // HTML "rules for choosing a navigable" (a new top-level traversable): creating it consumes the
    // opener's transient activation, in this call (the embedder's own consumption comes later, in a task):
    // a Picture-in-Picture window and its opener share their activation, which `window.open().close()` then
    // spends in both (WPT document-picture-in-picture/propagate-user-activation-*).
    if !same_context {
        entry_page.consume_transient_activation();
    }
    match popup {
        Some(popup) => {
            let mut popups = page.popups.borrow_mut();
            popups.retain(|(n, p)| !p.is_closed() && (!named || *n != target));
            popups.push((if named { target } else { String::new() }, popup.clone()));
            crate::popup::wrap_popup(s, page, &popup)
        }
        None if same_context => Ok(s.global().value()),
        None => Ok(s.null()),
    }
}

/// HTML "get an element's noopener" for a hyperlink or form that targets `target` with link
/// types `rel`: rel=noopener or noreferrer, or `_blank` without rel=opener.
pub(crate) fn element_noopener(rel: &str, target: Option<&str>) -> bool {
    let rel = rel.to_ascii_lowercase();
    let has = |t: &str| rel.split_ascii_whitespace().any(|r| r == t);
    if has("noopener") || has("noreferrer") {
        return true;
    }
    !has("opener") && target.is_some_and(|t| t.eq_ignore_ascii_case("_blank"))
}

/// The popup ticket for a hyperlink or form submission whose target may create a new
/// auxiliary browsing context (HTML "rules for choosing a navigable" with a new top-level
/// traversable): like `window.open`'s, it gives the popup its opener, its name ("" for
/// `_blank`) and a copy of this document's session storage. It goes unused when the name turns
/// out to be an existing frame. None for `_self`/`_top`/`_parent`, no target, or noopener (the
/// popup then has no opener and no name).
pub(crate) fn element_popup_ticket(
    page: &Rc<PageDom>,
    target: Option<&str>,
    noopener: bool,
    url: &str,
) -> Option<Rc<crate::popup::PopupTicket>> {
    let target = target.filter(|t| !t.is_empty())?;
    let lower = target.to_ascii_lowercase();
    // (A navigation to a blob URL of another top-level site's partition has no opener, whatever starts it.)
    let noopener = noopener
        || page.is_credentialless()
        || page.hooks().is_some_and(|h| h.coop_forces_noopener())
        || page.blob_navigation_forces_noopener(url);
    if noopener || matches!(lower.as_str(), "_self" | "_top" | "_parent") {
        return None;
    }
    let named = lower != "_blank";
    let mut session = crate::storage::StorageNamespace::default();
    if let Some(realm) = page.main_world_realm() {
        let scope = realm.scope();
        if let Ok(s) = &scope {
            session = copy_session_storage(s, page);
        }
    }
    let name = if named { target.to_owned() } else { String::new() };
    let (ticket, _popup) = crate::popup::PopupTicket::new(name, session);
    Some(ticket)
}

/// A new session storage namespace holding a copy of this document's
/// session storage area (HTML copies the opener's whole session storage
/// into a new top-level traversable). Only the document's own origin is
/// copied: the namespace does not expose other origins' areas, and a popup
/// starts there anyway. An opaque-origin document has no area to copy.
pub(crate) fn copy_session_storage(s: &Scope<'_>, page: &Rc<PageDom>) -> crate::storage::StorageNamespace {
    let copy = (|| -> JsResult<Option<crate::storage::StorageNamespace>> {
        let Some(origin) = crate::storage::tuple_origin(s, page) else { return Ok(None) };
        let storage = crate::storage::window_storage(s, page, true)?;
        let Some(storage) = storage.as_object() else { return Ok(None) };
        let key = storage.get_atom("key")?.as_object().ok_or(JsError::ContextDestroyed)?;
        let get = storage.get_atom("getItem")?.as_object().ok_or(JsError::ContextDestroyed)?;
        let length = storage.get_atom("length")?.to_number()? as u32;
        let mut entries = Vec::with_capacity(length as usize);
        for i in 0..length {
            let name = key.call(Some(storage), &[s.number(f64::from(i))])?;
            if name.is_null() {
                break;
            }
            let name = name.to_string()?;
            let value = get.call(Some(storage), &[s.string(&name)])?;
            if !value.is_null() {
                entries.push((name, value.to_string()?));
            }
        }
        let seed = crate::storage::StorageSeed::new(vec![(origin, entries)])
            .map_err(|e| JsError::Type(format!("cannot copy session storage: {e}").into()))?;
        Ok(Some(crate::storage::StorageNamespace::seeded(&seed)))
    })();
    match copy {
        Ok(Some(namespace)) => namespace,
        // SecurityError (opaque origin) or a disposed page: the popup starts empty.
        _ => crate::storage::StorageNamespace::default(),
    }
}

/// `window.find`: the next match of `needle` (ASCII case-insensitive unless `case_sensitive`)
/// within one text node of the document, after the selection's end (before its start when
/// `backwards`), wrapping around when `wrap`. The match becomes the selection.
fn find_text(page: &Rc<PageDom>, needle: &str, case_sensitive: bool, backwards: bool, wrap: bool) -> bool {
    if needle.is_empty() {
        return false;
    }
    let doc = page.document();
    let texts: Vec<(pyro_dom::NodeId, Vec<u16>)> = {
        fn collect_flat_texts(dom: &pyro_dom::Dom, node: pyro_dom::NodeId, out: &mut Vec<(pyro_dom::NodeId, Vec<u16>)>) {
            if dom.node_type(node).ok() == Some(pyro_dom::NodeType::Text) {
                if let Ok(Some(t)) = dom.text_content_ref(node) {
                    out.push((node, t.encode_utf16().collect()));
                }
                return;
            }
            if let Ok(Some(sr)) = dom.shadow_root(node) {
                collect_flat_texts(dom, sr, out);
                return;
            }
            if dom.element(node).is_ok_and(|e| e.is_html() && *e.local_name() == markup5ever::local_name!("slot")) {
                if let Ok(assigned) = dom.assigned_nodes(node, false) {
                    if !assigned.is_empty() {
                        for child in assigned {
                            collect_flat_texts(dom, child, out);
                        }
                        return;
                    }
                }
            }
            if let Ok(children) = dom.children(node) {
                for child in children {
                    collect_flat_texts(dom, child, out);
                }
            }
        }
        let dom = page.dom.borrow();
        let mut out = Vec::new();
        collect_flat_texts(&dom, doc, &mut out);
        out
    };
    let fold = |c: u16| if !case_sensitive && (b'A' as u16..=b'Z' as u16).contains(&c) { c + 32 } else { c };
    let needle: Vec<u16> = needle.encode_utf16().map(fold).collect();
    let matches = |text: &[u16], at: usize| text[at..at + needle.len()].iter().zip(&needle).all(|(&c, &n)| fold(c) == n);
    // Where the search starts: the text node of the selection's end (start), and the offset in it.
    let selection = crate::editing::selection_range(page);
    let from = selection.and_then(|(start, end)| {
        let point = if backwards { start } else { end };
        texts.iter().position(|(n, _)| *n == point.0).map(|i| (i, point.1 as usize))
    });
    let count = texts.len();
    let order: Vec<usize> = match (from, backwards) {
        (Some((i, _)), false) => (i..count).chain((0..=i).filter(|_| wrap)).collect(),
        (Some((i, _)), true) => (0..=i).rev().chain((i..count).rev().filter(|_| wrap)).collect(),
        (None, false) => (0..count).collect(),
        (None, true) => (0..count).rev().collect(),
    };
    for (step, &i) in order.iter().enumerate() {
        let (node, text) = &texts[i];
        if text.len() < needle.len() {
            continue;
        }
        let last = text.len() - needle.len();
        // Within the node the search starts from: only past (before) the selection.
        let (lo, hi) = match from {
            Some((at, offset)) if step == 0 && at == i => match backwards {
                false => (offset, last),
                true => (0, offset.saturating_sub(needle.len()).min(last)),
            },
            _ => (0, last),
        };
        if lo > hi {
            continue;
        }
        let found = match backwards {
            false => (lo..=hi).find(|&at| matches(text, at)),
            true => (lo..=hi).rev().find(|&at| matches(text, at)),
        };
        if let Some(at) = found {
            let searchable = {
                let dom = page.dom.borrow();
                dom.parent_element(*node).ok().flatten().is_some_and(|parent| {
                    page.layout().style().computed(&dom, parent).is_some_and(|s|
                        !s.inert && !s.in_display_none && !s.visibility_hidden)
                })
            };
            if !searchable { continue; }
            // As Chromium: selecting the match starts a selection (`selectstart` at its text, which
            // a listener may cancel).
            if !crate::input::fire_simple(page, *node, "selectstart", true, true) {
                return false;
            }
            crate::editing::set_selection(page, (*node, at as u32), (*node, (at + needle.len()) as u32));
            return true;
        }
    }
    false
}

/// Badging API (`navigator.setAppBadge(contents)`): validates `[EnforceRange] unsigned long long`.
pub(crate) fn set_app_badge<'s>(s: &Scope<'s>, a: pyro_js::Args<'s>) -> JsResult<Value<'s>> {
    if let Some(arg) = a.opt(0).filter(|v| !v.is_undefined()) {
        let n = arg.to_number()?;
        if !n.is_finite() || n < 0.0 || n > 9_007_199_254_740_991.0 {
            return Err(JsError::Type(
                "Failed to execute 'setAppBadge' on 'Navigator': Value is outside the 'unsigned long long' value range.".into(),
            ));
        }
    }
    resolved_undefined(s)
}

pub(crate) fn resolved_undefined<'s>(s: &Scope<'s>) -> JsResult<Value<'s>> {
    resolved_value(s, s.undefined())
}

pub(crate) fn resolved_value<'s>(s: &Scope<'s>, value: Value<'s>) -> JsResult<Value<'s>> {
    let promise = s.global().get_atom("Promise")?.as_object().ok_or_else(|| JsError::Type("Promise is not available".into()))?;
    let resolve = promise.get_atom("resolve")?.as_object().ok_or_else(|| JsError::Type("Promise.resolve is not available".into()))?;
    resolve.call(Some(promise), &[value])
}

fn is_http_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
}

fn validate_picker_mime(mime: &str) -> JsResult<()> {
    let mut parts = mime.split('/');
    let (Some(ty), Some(sub), None) = (parts.next(), parts.next(), parts.next()) else {
        return Err(JsError::Type(format!("Invalid MIME type '{mime}'.").into()));
    };
    if ty.is_empty() || sub.is_empty() || !ty.bytes().all(is_http_token_byte) || !sub.bytes().all(is_http_token_byte) {
        return Err(JsError::Type(format!("Invalid MIME type '{mime}'.").into()));
    }
    Ok(())
}

fn validate_picker_extension(ext: &str) -> JsResult<()> {
    if !ext.starts_with('.') || ext.len() > 16 || ext.ends_with('.') {
        return Err(JsError::Type(format!("Invalid file extension '{ext}'.").into()));
    }
    let rest = &ext.as_bytes()[1..];
    if rest.is_empty() || !rest.iter().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'.' | b'_' | b'-')) {
        return Err(JsError::Type(format!("Invalid file extension '{ext}'.").into()));
    }
    Ok(())
}

fn validate_file_picker_options<'s>(s: &Scope<'s>, opts: Value<'s>, has_types: bool) -> JsResult<()> {
    if opts.is_nullish() {
        return Ok(());
    }
    let Some(obj) = opts.as_object() else {
        return Err(JsError::Type("File picker options must be an object.".into()));
    };
    let start_in = obj.get_atom("startIn")?;
    if !start_in.is_undefined() {
        if start_in.is_null() {
            return Err(JsError::Type("Invalid startIn value: null.".into()));
        }
        if start_in.as_object().is_none() {
            let dir = crate::util::dom_string(start_in)?;
            if !matches!(dir.as_str(), "desktop" | "documents" | "downloads" | "music" | "pictures" | "videos") {
                return Err(JsError::Type(format!("Invalid well-known directory '{dir}'.").into()));
            }
        }
    }
    let id = obj.get_atom("id")?;
    if !id.is_undefined() {
        let id = crate::util::dom_string(id)?;
        if id.len() > 32 || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
            return Err(JsError::Type("Invalid starting directory id.".into()));
        }
    }
    if has_types {
        let exclude = obj.get_atom("excludeAcceptAllOption")?.to_bool();
        let types = obj.get_atom("types")?;
        if types.is_undefined() {
            if exclude {
                return Err(JsError::Type("File picker requires at least one accepted type.".into()));
            }
            return Ok(());
        }
        let seq = s.sequence(types, "types")?;
        let len = seq.get_atom("length")?.to_number()? as u32;
        if exclude && len == 0 {
            return Err(JsError::Type("File picker requires at least one accepted type.".into()));
        }
        let object_ctor = s.global().get_atom("Object")?.as_object().ok_or_else(|| JsError::Type("Object unavailable".into()))?;
        let keys_fn = object_ctor.get_atom("keys")?.as_object().ok_or_else(|| JsError::Type("Object.keys unavailable".into()))?;
        for i in 0..len {
            let entry = seq.get_index(i)?.as_object().ok_or_else(|| JsError::Type("FilePickerAcceptType must be an object.".into()))?;
            let accept = entry.get_atom("accept")?;
            if accept.is_undefined() {
                continue;
            }
            let accept_obj = accept.as_object().ok_or_else(|| JsError::Type("accept must be an object.".into()))?;
            let keys = keys_fn.call(None, &[accept])?.as_object().ok_or_else(|| JsError::Type("Object.keys failed".into()))?;
            let klen = keys.get_atom("length")?.to_number()? as u32;
            for k in 0..klen {
                let mime = crate::util::dom_string(keys.get_index(k)?)?;
                validate_picker_mime(&mime)?;
                let exts = accept_obj.get(&mime)?;
                if exts.as_object().is_some() {
                    let eseq = s.sequence(exts, "accept")?;
                    let elen = eseq.get_atom("length")?.to_number()? as u32;
                    for j in 0..elen {
                        let ext = crate::util::dom_string(eseq.get_index(j)?)?;
                        validate_picker_extension(&ext)?;
                    }
                } else {
                    let ext = crate::util::dom_string(exts)?;
                    validate_picker_extension(&ext)?;
                }
            }
        }
    }
    Ok(())
}

fn show_file_picker<'s>(s: &Scope<'s>, page: &Rc<PageDom>, opts: Value<'s>, has_types: bool) -> JsResult<Value<'s>> {
    validate_file_picker_options(s, opts, has_types)?;
    if crate::storage::tuple_origin(s, page).is_none() {
        return Err(JsError::dom("SecurityError", "File picker is unavailable in an opaque origin."));
    }
    if !page.has_transient_activation() {
        return Err(JsError::dom("SecurityError", "Must be handling a user gesture to show a file picker."));
    }
    Err(JsError::dom("AbortError", "The user aborted a request."))
}

fn navigator_install<'s>(s: &Scope<'s>, page: &Rc<PageDom>, a: &pyro_js::Args<'s>) -> JsResult<Value<'s>> {
    // Web Install API: optional WebInstallOptions dictionary { required USVString manifest; USVString? manifestId; }.
    if let Some(arg) = a.opt(0).filter(|v| !v.is_nullish()) {
        let Some(obj) = arg.as_object() else {
            return Err(JsError::Type("Failed to execute 'install' on 'Navigator': parameter 1 is not of type 'WebInstallOptions'.".into()));
        };
        let manifest_val = obj.get_atom("manifest")?;
        if manifest_val.is_undefined() {
            return Err(JsError::Type("Failed to execute 'install' on 'Navigator': Required member 'manifest' is missing.".into()));
        }
        let manifest = crate::util::dom_string(manifest_val)?;
        if manifest.trim().is_empty() || pyro_net::Url::parse(manifest.trim()).is_err() {
            return Err(JsError::Type("Failed to execute 'install' on 'Navigator': Invalid manifest URL.".into()));
        }
        let id_val = obj.get_atom("manifestId")?;
        if !id_val.is_nullish() {
            let id = crate::util::dom_string(id_val)?;
            if id.trim().is_empty() || pyro_net::Url::parse(id.trim()).is_err() {
                return Err(JsError::Type("Failed to execute 'install' on 'Navigator': Invalid manifestId URL.".into()));
            }
        }
    }
    if crate::storage::tuple_origin(s, page).is_none() || page.document_domain_sandboxed() {
        return Err(JsError::dom("SecurityError", "navigator.install() is not allowed in a sandboxed context."));
    }
    if !matches!(page.container(), crate::page::FrameContainer::Top) {
        return Err(JsError::dom("InvalidStateError", "navigator.install() is only allowed in top-level frames."));
    }
    if !page.has_transient_activation() {
        return Err(JsError::dom("NotAllowedError", "navigator.install() requires user activation."));
    }
    Err(JsError::dom("AbortError", "Installation aborted."))
}
