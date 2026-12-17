//! Event interfaces. One native `EventCore` per event; each realm that sees
//! it gets its own wrapper (isolated worlds), all sharing the state.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Instant;

use pyro_dom::events::{EventState, TargetKey};
use pyro_dom::NodeId;
use pyro_js::{Args, ClassDef, JsClass, JsError, JsResult, Object, Persistent, Scope, Value};

use crate::page::PageDom;
use crate::target::{page_of, target_value};
use crate::util::*;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum EventInterface {
    Event,
    CustomEvent,
    UiEvent,
    FocusEvent,
    MouseEvent,
    PointerEvent,
    WheelEvent,
    DragEvent,
    KeyboardEvent,
    InputEvent,
    CompositionEvent,
    TextEvent,
    TimeEvent,
    BeforeUnloadEvent,
    DeviceMotionEvent,
    DeviceOrientationEvent,
    ProgressEvent,
    ErrorEvent,
    PromiseRejectionEvent,
    SubmitEvent,
    FormDataEvent,
    PopStateEvent,
    HashChangeEvent,
    PageTransitionEvent,
    /// HTML `pagereveal`.
    PageRevealEvent,
    /// HTML `pageswap`.
    PageSwapEvent,
    /// Install element `installresult` (WICG install element, tentative).
    InstallResultEvent,
    MessageEvent,
    StorageEvent,
    MediaQueryListEvent,
    TouchEvent,
    AnimationEvent,
    TransitionEvent,
    ToggleEvent,
    CommandEvent,
    InterestEvent,
    TaskPriorityChangeEvent,
    /// CSS Containment `contentvisibilityautostatechange`.
    ContentVisibilityAutoStateChangeEvent,
    /// HTML-in-Canvas `paint` (`crate::html_in_canvas`).
    CanvasPaintEvent,
    /// HTML-in-Canvas `elementgeometryupdate` (`crate::html_in_canvas`).
    ElementGeometryUpdateEvent,
    /// CSS Scroll Snap 2 `scrollsnapchange` / `scrollsnapchanging`.
    SnapEvent,
    /// Made in JS on first use (`crate::editing_globals`): natively an
    /// Event wrapper with ClipboardEvent.prototype.
    ClipboardEvent,
    /// Gamepad API `GamepadEvent` (constructible only: this browser has no gamepads).
    GamepadEvent,
    /// EditContext API `TextUpdateEvent`.
    TextUpdateEvent,
}

/// One touch point (`Touch`): its target and viewport/screen position.
#[derive(Clone, Debug, Default)]
pub struct TouchPoint {
    pub identifier: i64,
    pub target: Option<TargetKey>,
    pub client_x: f64,
    pub client_y: f64,
    pub screen_x: f64,
    pub screen_y: f64,
    pub page_x: f64,
    pub page_y: f64,
    pub radius_x: f64,
    pub radius_y: f64,
    pub rotation_angle: f64,
    pub force: f64,
}

/// `TouchEvent.touches`, `targetTouches` and `changedTouches`.
#[derive(Clone, Debug, Default)]
pub struct TouchLists {
    pub touches: Vec<TouchPoint>,
    pub target_touches: Vec<TouchPoint>,
    pub changed_touches: Vec<TouchPoint>,
}

/// `StorageEvent.storageArea`: the receiving window's own `Storage` (resolved
/// in the observing realm), or one passed to the constructor.
pub enum StorageAreaRef {
    Window { session: bool },
    /// The unpartitioned area (id) a `StorageAccessHandle` of the receiving window handed out.
    Handle { session: bool, area: u64 },
    Object(Persistent),
}

/// Interface-specific fields (flat; unused fields keep defaults).
#[derive(Default)]
pub struct EventFields {
    pub(crate) previous_task_priority: Option<pyro_runtime::WebTaskPriority>,
    pub detail: f64,
    pub custom_detail: Option<Persistent>,
    /// `PageRevealEvent.viewTransition` / `PageSwapEvent.viewTransition` (null: no view
    /// transitions here, unless a constructor was given one).
    pub(crate) view_transition: Option<Persistent>,
    /// `PageSwapEvent.activation` (a NavigationActivation, or null).
    pub(crate) activation: Option<Persistent>,
    /// `UIEvent.view` given to a constructor or init method (a Window).
    pub view: Option<Persistent>,
    /// `UIEvent.sourceCapabilities` given to a constructor (an InputDeviceCapabilities).
    pub source_capabilities: Option<Persistent>,
    pub screen_x: f64,
    pub screen_y: f64,
    pub client_x: f64,
    pub client_y: f64,
    pub ctrl_key: bool,
    pub shift_key: bool,
    pub alt_key: bool,
    pub meta_key: bool,
    /// EventModifierInit `modifierAltGraph` and the like, by [`EXTRA_MODIFIERS`] bit.
    pub extra_modifiers: u16,
    pub button: i16,
    pub buttons: u16,
    pub related_target: Option<TargetKey>,
    /// Related target in another same-origin document (cross-document pointer boundary events).
    pub(crate) related_target_doc: Option<(std::rc::Weak<crate::PageDom>, TargetKey)>,
    pub(crate) pseudo_hit: Option<(TargetKey, pyro_dom::geometry::GeneratedHit)>,
    pub key: String,
    pub code: String,
    pub location: u32,
    pub repeat: bool,
    pub is_composing: bool,
    pub key_code: u32,
    pub char_code: u32,
    pub data: Option<String>,
    pub input_type: String,
    pub(crate) editing_range: Option<Box<(TargetKey, crate::range::StaticRangeData)>>,
    pub(crate) target_ranges: Vec<Rc<crate::range::RangeOwner>>,
    pub pointer_id: i32,
    pub pointer_type: String,
    pub is_primary: bool,
    pub width: f64,
    pub height: f64,
    pub pressure: f64,
    pub tangential_pressure: f64,
    pub tilt_x: f64,
    pub tilt_y: f64,
    pub twist: f64,
    /// `None`: the default, a pen perpendicular to the surface (π/2).
    pub altitude_angle: Option<f64>,
    pub azimuth_angle: f64,
    pub persistent_device_id: f64,
    /// `coalescedEvents` / `predictedEvents` of the init dictionary.
    pub coalesced_events: Vec<Persistent>,
    pub predicted_events: Vec<Persistent>,
    /// A trusted `pointermove`/`pointerrawupdate`'s coalesced list was made (it holds the event
    /// the input layer delivered), or this event is such a list's entry: no list of its own.
    pub(crate) coalesced_made: bool,
    /// `MouseEvent.movementX/Y`: set for trusted moves, or by the init dictionary.
    pub movement_x: f64,
    pub movement_y: f64,
    pub delta_x: f64,
    pub delta_y: f64,
    pub delta_z: f64,
    pub delta_mode: u32,
    pub momentum: bool,
    pub length_computable: bool,
    pub loaded: f64,
    pub total: f64,
    pub message: String,
    pub filename: String,
    pub lineno: u32,
    pub colno: u32,
    pub error: Option<Persistent>,
    pub promise: Option<Persistent>,
    pub reason: Option<Persistent>,
    /// `SubmitEvent.submitter`, and the `source` of `ToggleEvent` and
    /// `CommandEvent` (one event never has both).
    pub submitter: Option<TargetKey>,
    /// WebMCP: whether this submit event was invoked by an AI agent/tool, and its execution uuid.
    pub agent_invoked: bool,
    pub tool_exec_uuid: Option<u64>,
    pub tool_responded: bool,
    pub state: Option<Persistent>,
    /// `PopStateEvent.hasUAVisualTransition` (false for every popstate the browser fires: it
    /// draws no visual transition).
    pub has_ua_visual_transition: bool,
    /// `FormDataEvent.formData`.
    pub form_data: Option<Persistent>,
    pub old_url: String,
    pub new_url: String,
    pub persisted: bool,
    /// `InstallResultEvent.result` (an `InstallResult` value; empty reads as "aborted").
    pub install_result: &'static str,
    pub message_data: Option<Persistent>,
    /// Same-document Window source, resolved in the observing world without
    /// an event-to-global persistent root. Port messages have no source.
    pub message_source: Option<TargetKey>,
    /// Another window's `source` (a frame or popup posting here), resolved
    /// in the observing realm when read, so the event holds no root of it.
    pub message_source_window: Option<MessageSource>,
    /// `ports`: the transferred MessagePorts' new ports, in the receiver's realm.
    pub message_ports: Option<Persistent>,
    /// `MessageEvent.userActivation` (a `UserActivation`, or null).
    pub message_user_activation: Option<Persistent>,
    pub origin: String,
    /// The origin object supplied by message delivery. An author-provided
    /// MessageEventInit.origin is only a string, even if it spells a valid URL.
    pub(crate) message_origin: Option<Box<crate::origin::OriginValue>>,
    /// MessageEvent `lastEventId` (EventSource); None reads as "".
    pub last_event_id: Option<Box<str>>,
    pub(crate) data_transfer: Option<crate::data_transfer::DataTransferRef>,
    pub storage_key: Option<String>,
    pub storage_old: Option<String>,
    pub storage_new: Option<String>,
    pub storage_url: String,
    pub storage_area: Option<StorageAreaRef>,
    /// `MediaQueryListEvent.media` / `.matches`.
    pub media_query: String,
    pub media_matches: bool,
    pub touch: Option<Rc<TouchLists>>,
    pub(crate) touch_objects: Option<[Vec<Persistent>; 3]>,
    /// `AnimationEvent.animationName`.
    pub animation_name: String,
    pub css_animation: Option<Persistent>,
    /// A UA-fired animation or transition event's run (`animation` is looked up lazily).
    pub css_run: Option<u64>,
    /// `TransitionEvent.propertyName`.
    pub property_name: String,
    /// `elapsedTime` (seconds) and `pseudoElement` of both.
    pub elapsed_time: f64,
    pub pseudo_element: String,
    /// `TextUpdateEvent` payload (EditContext API).
    pub text_update: Option<crate::edit_context::TextUpdateFields>,
    /// `ToggleEvent.oldState` / `.newState`.
    pub old_state: String,
    pub new_state: String,
    /// `CommandEvent.command`.
    pub command: String,
    /// `ContentVisibilityAutoStateChangeEvent.skipped`.
    pub skipped: bool,
    /// `CanvasPaintEvent.changedElements`, and the frozen array made of
    /// them on first read ([SameObject]).
    pub changed_elements: Vec<NodeId>,
    pub changed_elements_array: Option<Persistent>,
    /// `SnapEvent.snapTargetBlock` / `.snapTargetInline`, each held for as long as the event
    /// exposes it.
    pub snap_targets: [Option<NodeId>; 2],
    pub snap_holds: Vec<crate::collections::NodeHold>,
    /// `DeviceOrientationEvent` `alpha`, `beta`, `gamma` (null: `None`) and `absolute`.
    pub(crate) device_orientation: [Option<f64>; 3],
    pub(crate) device_absolute: bool,
    /// `DeviceMotionEvent`'s members.
    pub(crate) device_motion: MotionFields,
}

/// `DeviceMotionEvent`'s `acceleration`, `accelerationIncludingGravity` and `rotationRate` (`None`: null; the
/// triplets are x, y, z and alpha, beta, gamma, each null when absent) and `interval`.
#[derive(Default, Clone)]
pub(crate) struct MotionFields {
    pub acceleration: Option<[Option<f64>; 3]>,
    pub gravity: Option<[Option<f64>; 3]>,
    pub rotation: Option<[Option<f64>; 3]>,
    pub interval: f64,
    /// The objects the three members returned: each is [SameObject] ([`motion_triplet`]).
    pub acceleration_object: Option<Persistent>,
    pub gravity_object: Option<Persistent>,
    pub rotation_object: Option<Persistent>,
}

/// Resolves a `MessageEvent.source` window in the realm reading it.
pub type MessageSource = Rc<dyn for<'s> Fn(&Scope<'s>) -> JsResult<Value<'s>>>;

/// Lazily-allocated storage for subclass-specific event fields so plain `Event`
/// instances do not allocate, zero-initialize, or drop ~1.5 KB of unused fields.
#[derive(Default)]
pub struct LazyEventFields(RefCell<Option<Box<EventFields>>>);

impl LazyEventFields {
    #[inline]
    pub fn is_allocated(&self) -> bool {
        self.0.borrow().is_some()
    }
    #[inline]
    pub fn with<R>(&self, f: impl FnOnce(&EventFields) -> R) -> Option<R> {
        self.0.borrow().as_deref().map(f)
    }
    #[inline]
    pub fn borrow(&self) -> std::cell::Ref<'_, EventFields> {
        if self.0.borrow().is_none() {
            *self.0.borrow_mut() = Some(Box::default());
        }
        std::cell::Ref::map(self.0.borrow(), |opt| opt.as_deref().unwrap())
    }
    #[inline]
    pub fn borrow_mut(&self) -> std::cell::RefMut<'_, EventFields> {
        std::cell::RefMut::map(self.0.borrow_mut(), |opt| opt.get_or_insert_with(Box::default).as_mut())
    }
}

pub struct EventCore {
    pub id: u64,
    pub page: Rc<PageDom>,
    pub iface: EventInterface,
    pub state: RefCell<EventState>,
    pub fields: LazyEventFields,
    held_nodes: RefCell<Vec<crate::collections::NodeHold>>,
    /// The target keys ([`EventCore::target_keys`]) the held nodes and the
    /// hidden edges of every live wrapper of this event were last brought in
    /// line with; `None` when some wrapper may be behind. A dispatch that
    /// leaves the keys as they were (nearly all) then has nothing to
    /// rewrite: the edges only depend on the keys.
    synced: Cell<Option<TargetKeys>>,
    /// Realms with a wrapper of this event that are not its page's (a
    /// sibling page's listener wrapped it first): [`EventCore::refresh_wrappers`]
    /// brings theirs in line too, or `synced` would skip them.
    foreign_realms: RefCell<Vec<pyro_js::WeakRealm>>,
}

/// An event's target, relatedTarget and submitter keys: what its hidden
/// edges and held nodes mirror.
type TargetKeys = [Option<TargetKey>; 3];

pub type EventData = Rc<EventCore>;

thread_local! {
    static TIME_ORIGIN: Instant = Instant::now();
}

/// `Event.timeStamp` of an event created now: the document's clock, so that
/// it shares `performance.now()`'s time origin and resolution. A page without
/// one (no embedder) counts from the first event of the thread.
fn now_ms(page: &PageDom) -> f64 {
    page.event_time().unwrap_or_else(|| TIME_ORIGIN.with(|t| t.elapsed().as_secs_f64() * 1000.0))
}

/// The document's clock now (`performance.now()`'s), as `Event.timeStamp`
/// reads it.
pub(crate) fn page_now_ms(page: &PageDom) -> f64 {
    now_ms(page)
}

impl EventCore {
    pub fn new(
        page: &Rc<PageDom>,
        iface: EventInterface,
        ty: &str,
        bubbles: bool,
        cancelable: bool,
        composed: bool,
    ) -> EventData {
        let mut st = EventState::new(ty, bubbles, cancelable, composed);
        st.time_stamp = now_ms(page);
        Rc::new(EventCore {
            id: page.next_event_id(),
            page: page.clone(),
            iface,
            state: RefCell::new(st),
            fields: LazyEventFields::default(),
            held_nodes: RefCell::new(Vec::new()),
            synced: Cell::new(None),
            foreign_realms: RefCell::new(Vec::new()),
        })
    }

    /// A trusted, browser-generated event.
    pub fn trusted(page: &Rc<PageDom>, iface: EventInterface, ty: &str, bubbles: bool, cancelable: bool) -> EventData {
        let e = Self::new(
            page,
            iface,
            ty,
            bubbles,
            cancelable,
            matches!(
                iface,
                EventInterface::MouseEvent
                    | EventInterface::PointerEvent
                    | EventInterface::KeyboardEvent
                    | EventInterface::InputEvent
                    | EventInterface::FocusEvent
                    | EventInterface::WheelEvent
                    | EventInterface::DragEvent
                    | EventInterface::UiEvent
                    | EventInterface::TouchEvent
            ) && !matches!(ty, "pointerenter" | "pointerleave" | "mouseenter" | "mouseleave"),
        );
        e.state.borrow_mut().is_trusted = true;
        e
    }

    /// The keys the event's hidden edges and held nodes mirror.
    fn target_keys(&self) -> TargetKeys {
        let (rt, sub) = self.fields.with(|f| (f.related_target, f.submitter)).unwrap_or((None, None));
        [self.state.borrow().target, rt, sub]
    }

    /// Keep native identities alive as long as the event exposes them.
    fn retain_targets(&self, keys: &TargetKeys) {
        let mut ids: [Option<NodeId>; 3] = [None; 3];
        {
            let dom = self.page.dom.borrow();
            for (id, key) in ids.iter_mut().zip(keys) {
                *id = key.and_then(|k| dom.key_node(k));
            }
        }
        let mut held = self.held_nodes.borrow_mut();
        held.retain(|h| ids.contains(&Some(h.id)));
        for id in ids.into_iter().flatten() {
            if !held.iter().any(|h| h.id == id) {
                if let Ok(h) = crate::collections::NodeHold::new(&self.page, id) {
                    held.push(h);
                }
            }
        }
    }

    fn trace_targets(&self, s: &Scope<'_>, wrapper: Object<'_>, keys: &TargetKeys) -> JsResult<()> {
        let data_transfer = self.fields.borrow().data_transfer.clone();
        if let Some(data_transfer) = data_transfer {
            s.set_hidden(wrapper, "__lpEventDataTransfer", data_transfer.get(s)?.value())?;
        }
        for (name, key) in ["__lpEventTarget", "__lpRelatedTarget", "__lpSubmitter"].into_iter().zip(keys) {
            // Hidden edges preserve wrapper identity/expandos without native GC cycles.
            s.set_hidden(wrapper, name, target_value(s, &self.page, *key)?)?;
        }
        Ok(())
    }

    /// Brings the hidden edges of an existing wrapper of this event in line
    /// with its keys, unless every wrapper's already are.
    fn sync_wrapper(&self, s: &Scope<'_>, wrapper: Object<'_>) -> JsResult<()> {
        let keys = self.target_keys();
        if self.synced.get() == Some(keys) {
            return Ok(());
        }
        // Other wrappers (other realms) stay behind until `refresh_wrappers`.
        self.synced.set(None);
        self.retain_targets(&keys);
        self.trace_targets(s, wrapper, &keys)
    }

    /// Traces a wrapper just made for this event: it had no edges yet. The
    /// other wrappers' standing is unchanged by it.
    fn trace_new_wrapper(&self, s: &Scope<'_>, wrapper: Object<'_>) -> JsResult<()> {
        let keys = self.target_keys();
        let others = self.synced.replace(None);
        self.retain_targets(&keys);
        self.trace_targets(s, wrapper, &keys)?;
        if others == Some(keys) {
            self.synced.set(others);
        }
        Ok(())
    }

    /// Brings the hidden edges of every wrapper of this event (and its held
    /// nodes) in line with its keys after they may have changed (a dispatch,
    /// an `init*Event` call). Nothing to do while they are in line already:
    /// the edges are a function of the keys, and every wrapper made since
    /// was traced with them.
    pub(crate) fn refresh_wrappers(&self) {
        let keys = self.target_keys();
        if self.synced.get() == Some(keys) {
            return;
        }
        self.synced.set(None);
        self.retain_targets(&keys);
        let mut realms: Vec<_> = self.page.realms.borrow().values().filter_map(|r| r.upgrade()).collect();
        {
            let mut foreign = self.foreign_realms.borrow_mut();
            foreign.retain(|r| r.upgrade().is_some());
            realms.extend(foreign.iter().filter_map(|r| r.upgrade()));
        }
        let mut traced = true;
        for realm in realms {
            if realm.is_deferred() {
                continue;
            }
            let Ok(s) = realm.scope() else { continue };
            if let Some(wrapper) = s.lookup_identity(self.page.event_identity(self.id)) {
                if let Err(err) = self.trace_targets(&s, wrapper, &keys) {
                    traced = false;
                    s.report_exception(&err);
                }
            }
        }
        if traced {
            self.synced.set(Some(keys));
        }
    }

    pub fn canceled(&self) -> bool {
        self.state.borrow().canceled
    }
}

/// Wraps `core` in `s`'s realm using the class matching its interface.
pub fn wrap_event<'s>(s: &Scope<'s>, core: &EventData) -> JsResult<Object<'s>> {
    let key = core.page.event_identity(core.id);
    if let Some(o) = s.lookup_identity(key) {
        core.sync_wrapper(s, o)?;
        return Ok(o);
    }
    // An event keeps its object when dispatched into a sibling document.
    if let Some(page) = crate::target::page_of(s).ok().filter(|p| !Rc::ptr_eq(p, &core.page)) {
        for realm in page.sibling_realms(s) {
            let Ok(owner) = realm.scope() else { continue };
            if let Some(o) = owner.lookup_identity(key) {
                core.sync_wrapper(&owner, o)?;
                if let Some(o) = pyro_js::Persistent::new(&owner, o.value()).get(s).as_object() {
                    return Ok(o);
                }
            }
        }
    }
    let d = core.clone();
    let wrapper = match core.iface {
        EventInterface::Event => s.wrap::<Event>(d, Some(key)),
        EventInterface::CustomEvent => s.wrap::<CustomEvent>(d, Some(key)),
        EventInterface::UiEvent => s.wrap::<UiEvent>(d, Some(key)),
        EventInterface::FocusEvent => s.wrap::<FocusEvent>(d, Some(key)),
        EventInterface::MouseEvent => s.wrap::<MouseEvent>(d, Some(key)),
        EventInterface::PointerEvent => s.wrap::<PointerEvent>(d, Some(key)),
        EventInterface::WheelEvent => s.wrap::<WheelEvent>(d, Some(key)),
        EventInterface::DragEvent => s.wrap::<DragEvent>(d, Some(key)),
        EventInterface::KeyboardEvent => s.wrap::<KeyboardEvent>(d, Some(key)),
        EventInterface::InputEvent => s.wrap::<InputEvent>(d, Some(key)),
        EventInterface::CompositionEvent => s.wrap::<CompositionEvent>(d, Some(key)),
        EventInterface::TextEvent => s.wrap::<TextEvent>(d, Some(key)),
        EventInterface::TimeEvent => s.wrap::<TimeEvent>(d, Some(key)),
        EventInterface::BeforeUnloadEvent => s.wrap::<BeforeUnloadEvent>(d, Some(key)),
        EventInterface::DeviceMotionEvent => s.wrap::<DeviceMotionEvent>(d, Some(key)),
        EventInterface::DeviceOrientationEvent => s.wrap::<DeviceOrientationEvent>(d, Some(key)),
        EventInterface::ProgressEvent => s.wrap::<ProgressEvent>(d, Some(key)),
        EventInterface::ErrorEvent => s.wrap::<ErrorEvent>(d, Some(key)),
        EventInterface::PromiseRejectionEvent => s.wrap::<PromiseRejectionEvent>(d, Some(key)),
        EventInterface::SubmitEvent => s.wrap::<SubmitEvent>(d, Some(key)),
        EventInterface::FormDataEvent => s.wrap::<FormDataEvent>(d, Some(key)),
        EventInterface::PopStateEvent => s.wrap::<PopStateEvent>(d, Some(key)),
        EventInterface::HashChangeEvent => s.wrap::<HashChangeEvent>(d, Some(key)),
        EventInterface::PageTransitionEvent => s.wrap::<PageTransitionEvent>(d, Some(key)),
        EventInterface::PageRevealEvent => s.wrap::<PageRevealEvent>(d, Some(key)),
        EventInterface::PageSwapEvent => s.wrap::<PageSwapEvent>(d, Some(key)),
        EventInterface::InstallResultEvent => s.wrap::<InstallResultEvent>(d, Some(key)),
        EventInterface::MessageEvent => s.wrap::<MessageEvent>(d, Some(key)),
        EventInterface::StorageEvent => s.wrap::<StorageEvent>(d, Some(key)),
        EventInterface::MediaQueryListEvent => s.wrap::<MediaQueryListEvent>(d, Some(key)),
        EventInterface::TouchEvent => s.wrap::<TouchEvent>(d, Some(key)),
        EventInterface::AnimationEvent => s.wrap::<AnimationEvent>(d, Some(key)),
        EventInterface::TransitionEvent => s.wrap::<TransitionEvent>(d, Some(key)),
        EventInterface::ToggleEvent => s.wrap::<ToggleEvent>(d, Some(key)),
        EventInterface::TaskPriorityChangeEvent => s.wrap::<crate::task_signal::TaskPriorityChangeEvent>(d, Some(key)),
        EventInterface::CommandEvent => s.wrap::<CommandEvent>(d, Some(key)),
        EventInterface::InterestEvent => s.wrap::<InterestEvent>(d, Some(key)),
        EventInterface::CanvasPaintEvent => s.wrap::<CanvasPaintEvent>(d, Some(key)),
        EventInterface::ElementGeometryUpdateEvent => s.wrap::<ElementGeometryUpdateEvent>(d, Some(key)),
        EventInterface::SnapEvent => s.wrap::<SnapEvent>(d, Some(key)),
        EventInterface::ContentVisibilityAutoStateChangeEvent => {
            s.wrap::<ContentVisibilityAutoStateChangeEvent>(d, Some(key))
        }
        EventInterface::ClipboardEvent => crate::editing_globals::wrap_clipboard_event(s, d, key),
        EventInterface::GamepadEvent => s.wrap::<GamepadEvent>(d, Some(key)),
        EventInterface::TextUpdateEvent => s.wrap::<crate::edit_context::TextUpdateEvent>(d, Some(key)),
    }?;
    define_unforgeables(s, &core.page, wrapper)?;
    if !core.page.realms.borrow().contains_key(&s.realm_id()) {
        core.foreign_realms.borrow_mut().push(s.realm().downgrade());
    }
    core.trace_new_wrapper(s, wrapper)?;
    Ok(wrapper)
}

/// `isTrusted` is [LegacyUnforgeable]: an own, non-configurable accessor of
/// every event object, with one getter per realm. Defined natively (a custom
/// accessor of the object, which runs no script); without that the realm's
/// installer defines it with the `Object.defineProperty` captured before page
/// script ran.
fn define_unforgeables<'s>(s: &Scope<'s>, page: &PageDom, wrapper: Object<'s>) -> JsResult<()> {
    static IS_TRUSTED: std::sync::OnceLock<pyro_js::OwnGetter> = std::sync::OnceLock::new();
    let getter = IS_TRUSTED.get_or_init(|| {
        pyro_js::OwnGetter::new::<Event>("isTrusted", pyro_js::GetterResult::Boolean, |s, event| {
            Ok(s.boolean(event.state.borrow().is_trusted))
        })
    });
    if s.define_own_getter(wrapper, getter) {
        return Ok(());
    }
    let realm = s.realm_id();
    let cached = page.event_unforgeables.borrow().get(&realm).map(|p| p.get(s));
    let install = match cached.and_then(|v| v.as_object()) {
        Some(install) => install,
        None => {
            let define = page.define_properties.borrow().get(&realm).map(|p| p.get(s));
            let define = match define {
                Some(define) => define,
                None => match s.global().get_atom("Object")?.as_object() {
                    Some(object) => object.get_atom("defineProperty")?,
                    None => return Ok(()),
                },
            };
            let getter = s.function("get isTrusted", |s, this, _args| {
                let event = s.unwrap::<Event>(this).ok_or_else(|| JsError::Type("Illegal invocation".into()))?;
                let trusted = event.state.borrow().is_trusted;
                Ok(s.boolean(trusted))
            })?;
            let make = s.eval(
                "(function (define, get) { const d = { get, set: undefined, enumerable: true, configurable: false };\n\
                 return function (event) { define(event, 'isTrusted', d); }; })",
                Some("pyro://internal/event-unforgeables.js"),
                1,
            )?;
            let Some(install) = make.as_object().map(|f| f.call(None, &[define, getter.value()])).transpose()? else {
                return Ok(());
            };
            let Some(install) = install.as_object() else { return Ok(()) };
            page.event_unforgeables.borrow_mut().insert(realm, Persistent::new(s, install.value()));
            install
        }
    };
    install.call(None, &[wrapper.value()])?;
    Ok(())
}

fn get_bool(init: Option<Object<'_>>, name: &'static str) -> JsResult<bool> {
    match init {
        Some(o) => Ok(o.get_atom(name)?.to_bool()),
        None => Ok(false),
    }
}
fn get_num(init: Option<Object<'_>>, name: &'static str, default: f64) -> JsResult<f64> {
    match init {
        Some(o) => {
            let v = o.get_atom(name)?;
            if v.is_undefined() {
                Ok(default)
            } else {
                v.to_number()
            }
        }
        None => Ok(default),
    }
}
fn get_str(init: Option<Object<'_>>, name: &'static str) -> JsResult<String> {
    match init {
        Some(o) => {
            let v = o.get_atom(name)?;
            if v.is_undefined() {
                Ok(String::new())
            } else {
                v.to_string()
            }
        }
        None => Ok(String::new()),
    }
}

/// Shared constructor: `new XEvent(type, init)`.
pub(crate) fn construct<'s, C: JsClass<Data = EventData>>(
    s: &Scope<'s>,
    new_target: Object<'s>,
    a: Args<'s>,
    iface: EventInterface,
    fill: fn(&Scope<'s>, &mut EventFields, Option<Object<'s>>) -> JsResult<()>,
) -> JsResult<Object<'s>> {
    let ty = arg_string(&a, 0, C::NAME)?;
    let page = page_of(s)?;
    let dictionary = a.get(1);
    if matches!(iface, EventInterface::InterestEvent | EventInterface::CommandEvent | EventInterface::ToggleEvent)
        && !dictionary.is_nullish()
        && !dictionary.is_object()
    {
        return Err(JsError::Type(format!("{}Init must be an object, null, or undefined", C::NAME).into()));
    }
    let init = dictionary.as_object();
    let core = EventCore::new(
        &page,
        iface,
        &ty,
        get_bool(init, "bubbles")?,
        get_bool(init, "cancelable")?,
        get_bool(init, "composed")?,
    );
    if !std::ptr::fn_addr_eq(fill, fill_none as fn(&Scope<'s>, &mut EventFields, Option<Object<'s>>) -> JsResult<()>) {
        fill(s, &mut core.fields.borrow_mut(), init)?;
    }
    // As in Chrome, only pointer events proper keep fractional coordinates:
    // mouse, wheel and drag events, and the PointerEvents that replaced
    // mouse events (click, auxclick, contextmenu), have integer ones.
    if matches!(iface, EventInterface::MouseEvent | EventInterface::WheelEvent | EventInterface::DragEvent)
        || (iface == EventInterface::PointerEvent && matches!(&*ty, "click" | "auxclick" | "contextmenu"))
    {
        let mut f = core.fields.borrow_mut();
        f.screen_x = f.screen_x.floor();
        f.screen_y = f.screen_y.floor();
        f.client_x = f.client_x.floor();
        f.client_y = f.client_y.floor();
    }
    if matches!(
        iface,
        EventInterface::UiEvent
            | EventInterface::FocusEvent
            | EventInterface::MouseEvent
            | EventInterface::PointerEvent
            | EventInterface::WheelEvent
            | EventInterface::DragEvent
            | EventInterface::KeyboardEvent
            | EventInterface::InputEvent
            | EventInterface::CompositionEvent
            | EventInterface::TouchEvent
    ) {
        core.fields.borrow_mut().view = view_init(s, init)?;
    }
    let key = page.event_identity(core.id);
    let wrapper = s.wrap_new::<C>(core.clone(), new_target, Some(key))?;
    define_unforgeables(s, &page, wrapper)?;
    // The event's first and only wrapper: traced, every wrapper is in line.
    let keys = core.target_keys();
    core.retain_targets(&keys);
    core.trace_targets(s, wrapper, &keys)?;
    core.synced.set(Some(keys));
    Ok(wrapper)
}

/// `UIEventInit.view`: a Window (this realm's global) or null.
fn view_init<'s>(s: &Scope<'s>, init: Option<Object<'s>>) -> JsResult<Option<Persistent>> {
    let Some(o) = init else { return Ok(None) };
    let v = o.get_atom("view")?;
    view_value(s, v)
}

fn view_value<'s>(s: &Scope<'s>, v: pyro_js::Value<'s>) -> JsResult<Option<Persistent>> {
    if v.is_null() || v.is_undefined() {
        return Ok(None);
    }
    // This realm's global, or another Window (its `window` is itself).
    let is_window = v.as_object().is_some_and(|o| {
        o.as_raw() == s.global().as_raw()
            || o.get_atom("window").is_ok_and(|w| w.as_object().is_some_and(|w| w.as_raw() == o.as_raw()))
    });
    if !is_window {
        return Err(JsError::Type("Failed to construct event: member view is not of type Window.".into()));
    }
    Ok(Some(Persistent::new(s, v)))
}

fn fill_none<'s>(_: &Scope<'s>, _: &mut EventFields, _: Option<Object<'s>>) -> JsResult<()> {
    Ok(())
}

fn fill_ui<'s>(s: &Scope<'s>, f: &mut EventFields, init: Option<Object<'s>>) -> JsResult<()> {
    f.detail = get_num(init, "detail", 0.0)?;
    if let Some(o) = init {
        let sc = o.get_atom("sourceCapabilities")?;
        if !sc.is_nullish() {
            if s.unwrap::<InputDeviceCapabilities>(sc).is_none() {
                return Err(JsError::Type(
                    "Failed to construct event: member sourceCapabilities is not of type InputDeviceCapabilities.".into(),
                ));
            }
            f.source_capabilities = Some(Persistent::new(s, sc));
        }
    }
    Ok(())
}

fn related<'s>(s: &Scope<'s>, init: Option<Object<'s>>) -> JsResult<Option<TargetKey>> {
    let Some(o) = init else { return Ok(None) };
    let v = o.get_atom("relatedTarget")?;
    if let Some(n) = s.unwrap::<crate::node::Node>(v) {
        return Ok(Some(n.target.key));
    }
    Ok(s.unwrap::<crate::target::EventTarget>(v).map(|t| t.key))
}

/// The modifier keys EventModifierInit names beyond ctrl/shift/alt/meta.
const EXTRA_MODIFIERS: &[(&str, &str)] = &[
    ("modifierAltGraph", "AltGraph"),
    ("modifierCapsLock", "CapsLock"),
    ("modifierFn", "Fn"),
    ("modifierFnLock", "FnLock"),
    ("modifierHyper", "Hyper"),
    ("modifierNumLock", "NumLock"),
    ("modifierScrollLock", "ScrollLock"),
    ("modifierSuper", "Super"),
    ("modifierSymbol", "Symbol"),
    ("modifierSymbolLock", "SymbolLock"),
];

fn fill_modifiers(f: &mut EventFields, init: Option<Object<'_>>) -> JsResult<()> {
    f.ctrl_key = get_bool(init, "ctrlKey")?;
    f.shift_key = get_bool(init, "shiftKey")?;
    f.alt_key = get_bool(init, "altKey")?;
    f.meta_key = get_bool(init, "metaKey")?;
    f.extra_modifiers = 0;
    for (bit, (init_name, _)) in EXTRA_MODIFIERS.iter().enumerate() {
        if get_bool(init, init_name)? {
            f.extra_modifiers |= 1 << bit;
        }
    }
    Ok(())
}

fn fill_mouse<'s>(s: &Scope<'s>, f: &mut EventFields, init: Option<Object<'s>>) -> JsResult<()> {
    fill_ui(s, f, init)?;
    fill_modifiers(f, init)?;
    f.screen_x = get_num(init, "screenX", 0.0)?;
    f.screen_y = get_num(init, "screenY", 0.0)?;
    f.client_x = get_num(init, "clientX", 0.0)?;
    f.client_y = get_num(init, "clientY", 0.0)?;
    f.button = get_num(init, "button", 0.0)? as i16;
    f.buttons = get_num(init, "buttons", 0.0)? as u16;
    f.movement_x = get_num(init, "movementX", 0.0)?;
    f.movement_y = get_num(init, "movementY", 0.0)?;
    f.related_target = related(s, init)?;
    Ok(())
}

fn fill_pointer<'s>(s: &Scope<'s>, f: &mut EventFields, init: Option<Object<'s>>) -> JsResult<()> {
    fill_mouse(s, f, init)?;
    f.pointer_id = get_num(init, "pointerId", 0.0)? as i32;
    f.width = get_num(init, "width", 1.0)?;
    f.height = get_num(init, "height", 1.0)?;
    f.pressure = get_num(init, "pressure", 0.0)?;
    f.pointer_type = get_str(init, "pointerType")?;
    f.is_primary = get_bool(init, "isPrimary")?;
    f.tangential_pressure = get_num(init, "tangentialPressure", 0.0)?;
    f.twist = get_num(init, "twist", 0.0)?;
    f.persistent_device_id = get_num(init, "persistentDeviceId", 0.0)?;
    // Pointer Events: tilt and the spherical angles are two forms of one
    // orientation; whichever the dictionary gives determines the other.
    let given = |name: &'static str| -> JsResult<Option<f64>> {
        match init.map(|o| o.get_atom(name)).transpose()? {
            Some(v) if !v.is_undefined() => Ok(Some(v.to_number()?)),
            _ => Ok(None),
        }
    };
    let (tilt_x, tilt_y) = (given("tiltX")?, given("tiltY")?);
    let (altitude, azimuth) = (given("altitudeAngle")?, given("azimuthAngle")?);
    if tilt_x.is_none() && tilt_y.is_none() && (altitude.is_some() || azimuth.is_some()) {
        let (altitude, azimuth) = (altitude.unwrap_or(std::f64::consts::FRAC_PI_2), azimuth.unwrap_or(0.0));
        (f.tilt_x, f.tilt_y) = spherical_to_tilt(altitude, azimuth);
        (f.altitude_angle, f.azimuth_angle) = (Some(altitude), azimuth);
    } else {
        (f.tilt_x, f.tilt_y) = (tilt_x.unwrap_or(0.0), tilt_y.unwrap_or(0.0));
        if altitude.is_none() && azimuth.is_none() {
            let (altitude, azimuth) = tilt_to_spherical(f.tilt_x, f.tilt_y);
            (f.altitude_angle, f.azimuth_angle) = (Some(altitude), azimuth);
        } else {
            (f.altitude_angle, f.azimuth_angle) =
                (Some(altitude.unwrap_or(std::f64::consts::FRAC_PI_2)), azimuth.unwrap_or(0.0));
        }
    }
    for (name, into) in [("coalescedEvents", &mut f.coalesced_events), ("predictedEvents", &mut f.predicted_events)] {
        let Some(list) = init.map(|o| o.get_atom(name)).transpose()?.filter(|v| !v.is_undefined()) else { continue };
        let events = s.sequence(list, name)?;
        let len = events.get_atom("length")?.to_number()? as u32;
        for i in 0..len {
            let event = events.get_index(i)?;
            if s.unwrap::<PointerEvent>(event).is_none() {
                return Err(JsError::Type(format!(
                    "Failed to construct 'PointerEvent': {name} must hold PointerEvents."
                ).into()));
            }
            into.push(Persistent::new(s, event));
        }
    }
    Ok(())
}

/// Pointer Events "converting between tiltX / tiltY and altitudeAngle /
/// azimuthAngle": spherical angles (radians) to tilt (degrees).
fn spherical_to_tilt(altitude: f64, azimuth: f64) -> (f64, f64) {
    use std::f64::consts::{FRAC_PI_2, PI};
    let (mut x, mut y) = (0.0, 0.0);
    if altitude == 0.0 {
        if azimuth == 0.0 || azimuth == 2.0 * PI {
            x = FRAC_PI_2;
        } else if azimuth == FRAC_PI_2 {
            y = FRAC_PI_2;
        } else if azimuth == PI {
            x = -FRAC_PI_2;
        } else if azimuth == 3.0 * FRAC_PI_2 {
            y = -FRAC_PI_2;
        } else if azimuth > 0.0 && azimuth < FRAC_PI_2 {
            (x, y) = (FRAC_PI_2, FRAC_PI_2);
        } else if azimuth > FRAC_PI_2 && azimuth < PI {
            (x, y) = (-FRAC_PI_2, FRAC_PI_2);
        } else if azimuth > PI && azimuth < 3.0 * FRAC_PI_2 {
            (x, y) = (-FRAC_PI_2, -FRAC_PI_2);
        } else if azimuth > 3.0 * FRAC_PI_2 && azimuth < 2.0 * PI {
            (x, y) = (FRAC_PI_2, -FRAC_PI_2);
        }
    } else {
        let tan_altitude = altitude.tan();
        x = (azimuth.cos() / tan_altitude).atan();
        y = (azimuth.sin() / tan_altitude).atan();
    }
    // `+ 0.0` turns a rounded -0 into +0 (`tiltX` reads 0, not -0).
    (x.to_degrees().round() + 0.0, y.to_degrees().round() + 0.0)
}

/// Tilt (degrees) to (altitudeAngle, azimuthAngle) in radians.
pub(crate) fn tilt_to_spherical(tilt_x: f64, tilt_y: f64) -> (f64, f64) {
    use std::f64::consts::{FRAC_PI_2, PI};
    let (x, y) = (tilt_x.to_radians(), tilt_y.to_radians());
    let flat = tilt_x.abs() == 90.0 || tilt_y.abs() == 90.0;
    let azimuth = if tilt_x == 0.0 {
        if tilt_y > 0.0 {
            FRAC_PI_2
        } else if tilt_y < 0.0 {
            3.0 * FRAC_PI_2
        } else {
            0.0
        }
    } else if tilt_y == 0.0 {
        if tilt_x < 0.0 {
            PI
        } else {
            0.0
        }
    } else if flat {
        0.0
    } else {
        let a = y.tan().atan2(x.tan());
        if a < 0.0 {
            a + 2.0 * PI
        } else {
            a
        }
    };
    let altitude = if flat {
        0.0
    } else if tilt_x == 0.0 {
        FRAC_PI_2 - y.abs()
    } else if tilt_y == 0.0 {
        FRAC_PI_2 - x.abs()
    } else {
        (1.0 / (x.tan().powi(2) + y.tan().powi(2)).sqrt()).atan()
    };
    (altitude, azimuth)
}

fn fill_wheel<'s>(s: &Scope<'s>, f: &mut EventFields, init: Option<Object<'s>>) -> JsResult<()> {
    fill_mouse(s, f, init)?;
    f.delta_x = get_num(init, "deltaX", 0.0)?;
    f.delta_y = get_num(init, "deltaY", 0.0)?;
    f.delta_z = get_num(init, "deltaZ", 0.0)?;
    f.delta_mode = get_num(init, "deltaMode", 0.0)? as u32;
    f.momentum = get_bool(init, "momentum")?;
    Ok(())
}

fn fill_keyboard<'s>(s: &Scope<'s>, f: &mut EventFields, init: Option<Object<'s>>) -> JsResult<()> {
    fill_ui(s, f, init)?;
    fill_modifiers(f, init)?;
    f.key = get_str(init, "key")?;
    f.code = get_str(init, "code")?;
    f.location = get_num(init, "location", 0.0)? as u32;
    f.repeat = get_bool(init, "repeat")?;
    f.is_composing = get_bool(init, "isComposing")?;
    f.key_code = get_num(init, "keyCode", 0.0)? as u32;
    f.char_code = get_num(init, "charCode", 0.0)? as u32;
    Ok(())
}

fn fill_input<'s>(s: &Scope<'s>, f: &mut EventFields, init: Option<Object<'s>>) -> JsResult<()> {
    fill_ui(s, f, init)?;
    f.data = match init {
        Some(o) => opt_dom_string(o.get_atom("data")?)?,
        None => None,
    };
    f.input_type = get_str(init, "inputType")?;
    f.is_composing = get_bool(init, "isComposing")?;
    if let Some(list) = init.map(|o| o.get_atom("targetRanges")).transpose()?.filter(|v| !v.is_undefined()) {
        let ranges = s.sequence(list, "targetRanges")?;
        let len = ranges.get_atom("length")?.to_number()? as u32;
        for i in 0..len {
            let item = ranges.get_index(i)?;
            let sr = s.unwrap::<crate::range::StaticRange>(item).ok_or_else(|| {
                JsError::Type("Failed to construct 'InputEvent': targetRanges must hold StaticRanges.".into())
            })?;
            f.target_ranges.push(crate::range::RangeOwner::from_static(&sr)?);
        }
    }
    Ok(())
}

fn fill_focus<'s>(s: &Scope<'s>, f: &mut EventFields, init: Option<Object<'s>>) -> JsResult<()> {
    fill_ui(s, f, init)?;
    f.related_target = related(s, init)?;
    Ok(())
}

fn fill_custom<'s>(s: &Scope<'s>, f: &mut EventFields, init: Option<Object<'s>>) -> JsResult<()> {
    if let Some(o) = init {
        let d = o.get_atom("detail")?;
        if !d.is_undefined() {
            f.custom_detail = Some(Persistent::new(s, d));
        }
    }
    Ok(())
}

fn fill_progress<'s>(_: &Scope<'s>, f: &mut EventFields, init: Option<Object<'s>>) -> JsResult<()> {
    f.length_computable = get_bool(init, "lengthComputable")?;
    f.loaded = get_num(init, "loaded", 0.0)?;
    f.total = get_num(init, "total", 0.0)?;
    Ok(())
}

fn fill_error<'s>(s: &Scope<'s>, f: &mut EventFields, init: Option<Object<'s>>) -> JsResult<()> {
    f.message = get_str(init, "message")?;
    f.filename = get_str(init, "filename")?;
    f.lineno = get_num(init, "lineno", 0.0)? as u32;
    f.colno = get_num(init, "colno", 0.0)? as u32;
    if let Some(o) = init {
        let e = o.get_atom("error")?;
        if !e.is_undefined() {
            f.error = Some(Persistent::new(s, e));
        }
    }
    Ok(())
}

fn fill_storage<'s>(s: &Scope<'s>, f: &mut EventFields, init: Option<Object<'s>>) -> JsResult<()> {
    let Some(o) = init else { return Ok(()) };
    let nullable = |name: &'static str| -> JsResult<Option<String>> {
        let v = o.get_atom(name)?;
        if v.is_undefined() || v.is_null() {
            Ok(None)
        } else {
            Ok(Some(crate::util::dom_string(v)?))
        }
    };
    f.storage_key = nullable("key")?;
    f.storage_old = nullable("oldValue")?;
    f.storage_new = nullable("newValue")?;
    f.storage_url = get_str(Some(o), "url")?;
    let area = o.get_atom("storageArea")?;
    if !area.is_undefined() && !area.is_null() {
        if !crate::storage::is_storage(s, area) {
            return Err(JsError::Type("StorageEvent: storageArea is not a Storage".into()));
        }
        f.storage_area = Some(StorageAreaRef::Object(Persistent::new(s, area)));
    }
    Ok(())
}

fn fill_popstate<'s>(s: &Scope<'s>, f: &mut EventFields, init: Option<Object<'s>>) -> JsResult<()> {
    // PopStateEventInit members in lexicographic order.
    f.has_ua_visual_transition = get_bool(init, "hasUAVisualTransition")?;
    if let Some(o) = init {
        f.state = Some(Persistent::new(s, o.get_atom("state")?));
    }
    Ok(())
}

fn fill_hashchange<'s>(_: &Scope<'s>, f: &mut EventFields, init: Option<Object<'s>>) -> JsResult<()> {
    f.old_url = get_str(init, "oldURL")?;
    f.new_url = get_str(init, "newURL")?;
    Ok(())
}

fn fill_media_query<'s>(_: &Scope<'s>, f: &mut EventFields, init: Option<Object<'s>>) -> JsResult<()> {
    f.media_query = get_str(init, "media")?;
    f.media_matches = get_bool(init, "matches")?;
    Ok(())
}

fn fill_message<'s>(s: &Scope<'s>, f: &mut EventFields, init: Option<Object<'s>>) -> JsResult<()> {
    if let Some(o) = init {
        f.message_data = Some(Persistent::new(s, o.get_atom("data")?));
        let ports = o.get_atom("ports")?;
        if let Some(list) = ports.as_object() {
            // sequence<MessagePort>: iterate via @@iterator (WebIDL sequence conversion).
            let sym_iter = s
                .global()
                .get_atom("Symbol")?
                .as_object()
                .ok_or_else(|| JsError::Type("Failed to construct 'MessageEvent': The provided value cannot be converted to a sequence.".into()))?
                .get_atom("iterator")?;
            let iter_fn = list.get_key(sym_iter)?.as_object().ok_or_else(|| {
                JsError::Type("Failed to construct 'MessageEvent': The provided value cannot be converted to a sequence.".into())
            })?;
            let iter = iter_fn.call(Some(list), &[])?.as_object().ok_or_else(|| {
                JsError::Type("Failed to construct 'MessageEvent': The provided value cannot be converted to a sequence.".into())
            })?;
            let next_fn = iter.get_atom("next")?.as_object().ok_or_else(|| {
                JsError::Type("Failed to construct 'MessageEvent': The provided value cannot be converted to a sequence.".into())
            })?;
            let copy = s.array(&[])?;
            let mut idx = 0u32;
            loop {
                let step = next_fn.call(Some(iter), &[])?.as_object().ok_or_else(|| {
                    JsError::Type("Iterator result is not an object".into())
                })?;
                if step.get_atom("done")?.to_bool() {
                    break;
                }
                let port = step.get_atom("value")?;
                if s.unwrap::<crate::message_channel::MessagePort>(port).is_none() {
                    return Err(JsError::Type(
                        "Failed to construct 'MessageEvent': Failed to read the 'ports' property from 'MessageEventInit': Failed to convert value to 'MessagePort'.".into(),
                    ));
                }
                copy.set_index(idx, port)?;
                idx += 1;
            }
            f.message_ports = Some(Persistent::new(s, copy.value()));
        } else if !ports.is_undefined() {
            return Err(JsError::Type(
                "Failed to construct 'MessageEvent': The provided value cannot be converted to a sequence.".into(),
            ));
        }
    }
    f.origin = get_str(init, "origin")?;
    let last_event_id = get_str(init, "lastEventId")?;
    f.last_event_id = (!last_event_id.is_empty()).then(|| last_event_id.into());
    // `userActivation` (a UserActivation or null; null by default).
    if let Some(o) = init {
        let activation = o.get_atom("userActivation")?;
        if !activation.is_nullish() {
            if s.unwrap::<crate::user_activation::UserActivation>(activation).is_none() {
                return Err(JsError::Type(
                    "Failed to construct 'MessageEvent': Failed to read the 'userActivation' property from 'MessageEventInit': Failed to convert value to 'UserActivation'.".into(),
                ));
            }
            f.message_user_activation = Some(Persistent::new(s, activation));
        }
    }
    // `source` (a WindowProxy, MessagePort or ServiceWorker; null by default): given back as is.
    if let Some(o) = init {
        let source = o.get_atom("source")?;
        if !source.is_nullish() {
            let source = Persistent::new(s, source);
            f.message_source_window = Some(Rc::new(move |s| Ok(s.rehome(source.get(s)))));
        }
    }
    Ok(())
}

fn css_event_animation<'s>(s: &Scope<'s>, init: Option<Object<'s>>, transition: bool) -> JsResult<Option<Persistent>> {
    let Some(init) = init else { return Ok(None) };
    let value = init.get_atom("animation")?;
    if value.is_undefined() || value.is_null() { return Ok(None); }
    crate::animations::validate_event_animation(s, value, transition)?;
    Ok(Some(Persistent::new(s, value)))
}

/// `AnimationEvent.animation` / `TransitionEvent.animation`: the dictionary's object, or for an
/// event the UA fired the script object of the run it belongs to (null once the run is gone).
fn css_event_animation_of<'s>(s: &Scope<'s>, e: &EventData) -> JsResult<Value<'s>> {
    let (given, run) = {
        let fields = e.fields.borrow();
        (fields.css_animation.as_ref().map(|value| value.get(s)), fields.css_run)
    };
    match (given, run) {
        (Some(value), _) => Ok(value),
        (None, Some(run)) => crate::animations::run_object(s, run),
        (None, None) => Ok(s.null()),
    }
}

fn css_event_elapsed_time(init: Option<Object<'_>>) -> JsResult<f64> {
    let elapsed = get_num(init, "elapsedTime", 0.0)?;
    if !elapsed.is_finite() {
        return Err(JsError::Type("elapsedTime is not a finite number.".into()));
    }
    Ok(elapsed)
}

fn fill_animation<'s>(s: &Scope<'s>, f: &mut EventFields, init: Option<Object<'s>>) -> JsResult<()> {
    f.css_animation = css_event_animation(s, init, false)?;
    f.animation_name = get_str(init, "animationName")?;
    f.elapsed_time = css_event_elapsed_time(init)?;
    f.pseudo_element = get_str(init, "pseudoElement")?;
    Ok(())
}

fn fill_transition<'s>(s: &Scope<'s>, f: &mut EventFields, init: Option<Object<'s>>) -> JsResult<()> {
    f.css_animation = css_event_animation(s, init, true)?;
    f.property_name = get_str(init, "propertyName")?;
    f.elapsed_time = css_event_elapsed_time(init)?;
    f.pseudo_element = get_str(init, "pseudoElement")?;
    Ok(())
}

fn fill_pagetransition<'s>(_: &Scope<'s>, f: &mut EventFields, init: Option<Object<'s>>) -> JsResult<()> {
    f.persisted = get_bool(init, "persisted")?;
    Ok(())
}

/// `PageRevealEventInit` / `PageSwapEventInit`: `viewTransition` and (for PageSwapEvent)
/// `activation`, each an object or null.
fn fill_page_reveal_swap<'s>(s: &Scope<'s>, f: &mut EventFields, init: Option<Object<'s>>) -> JsResult<()> {
    if let Some(o) = init {
        for (name, slot) in [("activation", &mut f.activation), ("viewTransition", &mut f.view_transition)] {
            let v = o.get(name)?;
            *slot = (!v.is_undefined() && !v.is_null()).then(|| Persistent::new(s, v));
        }
    }
    Ok(())
}

/// `InstallResultEventInit.result`: an `InstallResult` enum value, "aborted" when omitted.
fn fill_install_result<'s>(_: &Scope<'s>, f: &mut EventFields, init: Option<Object<'s>>) -> JsResult<()> {
    let value = match init {
        Some(o) => o.get_atom("result")?,
        None => return Ok(()),
    };
    if value.is_undefined() {
        return Ok(());
    }
    let result = value.to_string()?;
    f.install_result = match result.as_str() {
        "success" => "success",
        "aborted" => "aborted",
        "invalid-data" => "invalid-data",
        _ => {
            return Err(JsError::Type(
                format!(
                    "Failed to construct 'InstallResultEvent': Failed to read the 'result' property from 'InstallResultEventInit': The provided value '{result}' is not a valid enum value of type InstallResult."
                )
                .into(),
            ))
        }
    };
    Ok(())
}

fn fill_submit<'s>(s: &Scope<'s>, f: &mut EventFields, init: Option<Object<'s>>) -> JsResult<()> {
    if let Some(o) = init {
        // `HTMLElement? submitter = null`: anything but null/undefined or a node is a TypeError.
        let v = o.get_atom("submitter")?;
        if v.is_nullish() {
            return Ok(());
        }
        let Some(n) = s.unwrap::<crate::node::Node>(v) else {
            return Err(JsError::type_error(
                "Failed to construct 'SubmitEvent': Failed to read the 'submitter' property from 'SubmitEventInit': The provided value is not of type 'HTMLElement'.",
            ));
        };
        f.submitter = Some(n.target.key);
    }
    Ok(())
}

fn event_target_value<'s>(s: &Scope<'s>, e: &EventData, this: Object<'s>) -> JsResult<Value<'s>> {
    let k = e.state.borrow().target;
    let v = target_value(s, &e.page, k)?;
    if v.is_null() && matches!(k, Some(TargetKey::Other(_))) {
        if let Some(h) = s.get_hidden(this, "__lpEventTarget")? {
            if !h.is_null() {
                return Ok(h);
            }
        }
    }
    Ok(v)
}

pub struct Event;
impl JsClass for Event {
    const NAME: &'static str = "Event";
    type Data = EventData;
    type Parent = pyro_js::NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(1, |s, nt, a| construct::<Event>(s, nt, a, EventInterface::Event, fill_none));
        def.constant("NONE", 0.0);
        def.constant("CAPTURING_PHASE", 1.0);
        def.constant("AT_TARGET", 2.0);
        def.constant("BUBBLING_PHASE", 3.0);
        def.getter("type", |s, e| Ok(s.string(&e.state.borrow().ty)));
        def.getter_this("target", |s, e, this| event_target_value(s, e, this));
        def.getter_this("srcElement", |s, e, this| event_target_value(s, e, this));
        def.getter("currentTarget", |s, e| {
            let k = e.state.borrow().current_target;
            target_value(s, &e.page, k)
        });
        def.getter("eventPhase", |s, e| Ok(s.number(e.state.borrow().phase as u16 as f64)));
        def.getter("bubbles", |s, e| Ok(s.boolean(e.state.borrow().bubbles)));
        def.getter("cancelable", |s, e| Ok(s.boolean(e.state.borrow().cancelable)));
        def.getter("composed", |s, e| Ok(s.boolean(e.state.borrow().composed)));
        def.getter("defaultPrevented", |s, e| Ok(s.boolean(e.state.borrow().canceled)));
        // `isTrusted` is an own property of each event (`define_unforgeables`).
        def.getter("timeStamp", |s, e| Ok(s.number(e.state.borrow().time_stamp)));
        def.accessor(
            "returnValue",
            |s, e| Ok(s.boolean(!e.state.borrow().canceled)),
            |_s, e, v| {
                if !v.to_bool() {
                    e.state.borrow_mut().prevent_default();
                }
                Ok(())
            },
        );
        def.accessor(
            "cancelBubble",
            |s, e| Ok(s.boolean(e.state.borrow().stop_propagation)),
            |_s, e, v| {
                if v.to_bool() {
                    e.state.borrow_mut().stop_propagation = true;
                }
                Ok(())
            },
        );
        def.method("stopPropagation", 0, |s, e, _a| {
            e.state.borrow_mut().stop_propagation = true;
            Ok(s.undefined())
        });
        def.method("stopImmediatePropagation", 0, |s, e, _a| {
            let mut st = e.state.borrow_mut();
            st.stop_propagation = true;
            st.stop_immediate = true;
            Ok(s.undefined())
        });
        def.method("preventDefault", 0, |s, e, _a| {
            e.state.borrow_mut().prevent_default();
            Ok(s.undefined())
        });
        def.pure_method("composedPath", 0, |s, e, _a| {
            let path = e.page.dom.borrow().composed_path(&e.state.borrow());
            let mut vals = pyro_js::RootedVec::new();
            for k in path {
                vals.push(s, target_value(s, &e.page, Some(k))?);
            }
            Ok(s.array(&vals.iter(s).collect::<Vec<_>>())?.value())
        });
        def.method("initEvent", 1, |s, e, a| {
            let ty = arg_string(&a, 0, "Event.initEvent")?;
            let mut st = e.state.borrow_mut();
            if st.dispatching {
                return Ok(s.undefined());
            }
            st.ty = pyro_dom::LocalName::from(ty.as_str());
            st.bubbles = a.get(1).to_bool();
            st.cancelable = a.get(2).to_bool();
            st.initialized = true;
            st.stop_propagation = false;
            st.stop_immediate = false;
            st.canceled = false;
            st.is_trusted = false;
            st.target = None;
            drop(st);
            e.refresh_wrappers();
            Ok(s.undefined())
        });
    }
}

pub struct CustomEvent;
impl JsClass for CustomEvent {
    const NAME: &'static str = "CustomEvent";
    type Data = EventData;
    type Parent = Event;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(1, |s, nt, a| construct::<CustomEvent>(s, nt, a, EventInterface::CustomEvent, fill_custom));
        def.getter("detail", |s, e| Ok(e.fields.borrow().custom_detail.as_ref().map_or(s.null(), |p| p.get(s))));
        def.method("initCustomEvent", 1, |s, e, a| {
            let ty = arg_string(&a, 0, "CustomEvent.initCustomEvent")?;
            if e.state.borrow().dispatching {
                return Ok(s.undefined());
            }
            init_event_state(e, &ty, a.get(1).to_bool(), a.get(2).to_bool());
            // `optional any detail = null`.
            let detail = a.get(3);
            e.fields.borrow_mut().custom_detail = (!detail.is_undefined()).then(|| Persistent::new(s, detail));
            e.refresh_wrappers();
            Ok(s.undefined())
        });
    }
}

/// `InputDeviceCapabilities` (WICG Input Device Capabilities).
#[derive(Clone, Copy, Default)]
pub struct InputDeviceCapabilitiesData {
    pub fires_touch_events: bool,
    pub pointer_movement_scrolls: bool,
}

pub struct InputDeviceCapabilities;
impl JsClass for InputDeviceCapabilities {
    const NAME: &'static str = "InputDeviceCapabilities";
    type Data = InputDeviceCapabilitiesData;
    type Parent = pyro_js::NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(0, |s, nt, a| {
            let init = if a.is_empty() || a.get(0).is_undefined() || a.get(0).is_null() {
                None
            } else if let Some(o) = a.get(0).as_object() {
                Some(o)
            } else {
                return Err(JsError::Type(
                    "Failed to construct 'InputDeviceCapabilities': parameter 1 ('deviceInitDict') is not an object."
                        .into(),
                ));
            };
            let data = InputDeviceCapabilitiesData {
                fires_touch_events: get_bool(init, "firesTouchEvents")?,
                pointer_movement_scrolls: get_bool(init, "pointerMovementScrolls")?,
            };
            s.wrap_new::<Self>(data, nt, None)
        });
        def.getter("firesTouchEvents", |s, d| Ok(s.boolean(d.fires_touch_events)));
        def.getter("pointerMovementScrolls", |s, d| Ok(s.boolean(d.pointer_movement_scrolls)));
    }
}

pub struct UiEvent;
impl JsClass for UiEvent {
    const NAME: &'static str = "UIEvent";
    type Data = EventData;
    type Parent = Event;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(1, |s, nt, a| construct::<UiEvent>(s, nt, a, EventInterface::UiEvent, fill_ui));
        def.getter("detail", |s, e| Ok(s.number(e.fields.borrow().detail)));
        def.getter("view", |s, e| {
            if let Some(view) = &e.fields.borrow().view {
                return Ok(view.get(s));
            }
            // Trusted UI events carry the window; synthetic ones default to null.
            Ok(if e.state.borrow().is_trusted { s.global().value() } else { s.null() })
        });
        def.getter("sourceCapabilities", |s, e| {
            Ok(e.fields.borrow().source_capabilities.as_ref().map_or_else(|| s.null(), |p| p.get(s)))
        });
        def.method("initUIEvent", 1, |s, e, a| {
            let ty = arg_string(&a, 0, "UIEvent.initUIEvent")?;
            if e.state.borrow().dispatching {
                return Ok(s.undefined());
            }
            init_ui_event(s, e, &ty, &a)?;
            e.refresh_wrappers();
            Ok(s.undefined())
        });
        def.getter("pseudoTarget", |s, e| {
            let Some((owner, hit)) = e.fields.borrow().pseudo_hit.clone() else { return Ok(s.null()) };
            let state = e.state.borrow();
            if !state.is_trusted || !state.dispatching || state.current_target.is_none() || state.target != Some(owner) {
                return Ok(s.null());
            }
            drop(state);
            let element = target_value(s, &e.page, Some(owner))?;
            let (kind, marker) = hit.selectors();
            crate::pseudo_element::MODULE.helper(s, &e.page, "fromHit", &[element, s.string(kind), s.boolean(marker)])
        });
        def.getter("which", |s, e| {
            let f = e.fields.borrow();
            Ok(s.number(match e.iface {
                EventInterface::KeyboardEvent => f.key_code as f64,
                EventInterface::MouseEvent
                | EventInterface::PointerEvent
                | EventInterface::WheelEvent
                | EventInterface::DragEvent => (f.button + 1) as f64,
                _ => 0.0,
            }))
        });
    }
}

/// The shared `initUIEvent(type, bubbles, cancelable, view, detail)` prefix of
/// the legacy UI event initializers (`a[0..5]`). The caller has checked the
/// dispatch flag.
fn init_ui_event<'s>(s: &Scope<'s>, e: &EventData, ty: &str, a: &Args<'s>) -> JsResult<()> {
    init_event_state(e, ty, a.get(1).to_bool(), a.get(2).to_bool());
    let view = view_value(s, a.get(3))?;
    let mut f = e.fields.borrow_mut();
    f.view = view;
    f.detail = init_num(a, 4)?;
    Ok(())
}

/// An optional numeric initializer argument: missing is 0.
fn init_num<'s>(a: &Args<'s>, i: usize) -> JsResult<f64> {
    let v = a.get(i);
    if v.is_undefined() {
        Ok(0.0)
    } else {
        v.to_number()
    }
}

/// An optional `EventTarget?` initializer argument.
fn init_target<'s>(s: &Scope<'s>, v: pyro_js::Value<'s>) -> Option<TargetKey> {
    if let Some(n) = s.unwrap::<crate::node::Node>(v) {
        return Some(n.target.key);
    }
    s.unwrap::<crate::target::EventTarget>(v).map(|t| t.key)
}

/// `initEvent`-style reinitialization of the shared event state.
fn init_event_state(e: &EventData, ty: &str, bubbles: bool, cancelable: bool) {
    let mut st = e.state.borrow_mut();
    st.ty = pyro_dom::LocalName::from(ty);
    st.bubbles = bubbles;
    st.cancelable = cancelable;
    st.initialized = true;
    st.stop_propagation = false;
    st.stop_immediate = false;
    st.canceled = false;
    st.is_trusted = false;
    st.target = None;
}

/// Legacy `TextEvent` (`document.createEvent("TextEvent")`): no constructor.
pub struct TextEvent;
impl JsClass for TextEvent {
    const NAME: &'static str = "TextEvent";
    type Data = EventData;
    type Parent = UiEvent;
    fn define(def: &mut ClassDef<Self>) {
        def.getter("data", |s, e| Ok(s.string(e.fields.borrow().data.as_deref().unwrap_or(""))));
        def.method("initTextEvent", 1, |s, e, a| {
            let ty = arg_string(&a, 0, "TextEvent.initTextEvent")?;
            if e.state.borrow().dispatching {
                return Ok(s.undefined());
            }
            init_event_state(e, &ty, a.get(1).to_bool(), a.get(2).to_bool());
            let view = view_value(s, a.get(3))?;
            let data = if a.get(4).is_undefined() { "undefined".to_owned() } else { dom_string(a.get(4))? };
            let mut f = e.fields.borrow_mut();
            f.view = view;
            f.data = Some(data);
            drop(f);
            e.refresh_wrappers();
            Ok(s.undefined())
        });
    }
}

/// SMIL `TimeEvent`: no constructor, `view`, `detail`, and `initTimeEvent`.
pub struct TimeEvent;
impl JsClass for TimeEvent {
    const NAME: &'static str = "TimeEvent";
    type Data = EventData;
    type Parent = Event;
    fn define(def: &mut ClassDef<Self>) {
        def.getter("view", |s, e| {
            if let Some(view) = &e.fields.borrow().view {
                return Ok(view.get(s));
            }
            Ok(if e.state.borrow().is_trusted { s.global().value() } else { s.null() })
        });
        def.getter("detail", |s, e| Ok(s.number(e.fields.borrow().detail)));
        def.method("initTimeEvent", 1, |s, e, a| {
            let ty = arg_string(&a, 0, "TimeEvent.initTimeEvent")?;
            if e.state.borrow().dispatching {
                return Ok(s.undefined());
            }
            init_event_state(e, &ty, false, false);
            let view = view_value(s, a.get(1))?;
            let detail = if a.get(2).is_undefined() { 0.0 } else { f64::from(to_i32(a.get(2))?) };
            let mut f = e.fields.borrow_mut();
            f.view = view;
            f.detail = detail;
            drop(f);
            e.refresh_wrappers();
            Ok(s.undefined())
        });
    }
}

pub struct BeforeUnloadEvent;
impl JsClass for BeforeUnloadEvent {
    const NAME: &'static str = "BeforeUnloadEvent";
    type Data = EventData;
    type Parent = Event;
    fn define(def: &mut ClassDef<Self>) {
        def.accessor(
            "returnValue",
            |s, e| Ok(s.string(e.fields.borrow().data.as_deref().unwrap_or(""))),
            |_s, e, v| {
                e.fields.borrow_mut().data = Some(dom_string(v)?);
                Ok(())
            },
        );
    }
}

/// `double?` of a dictionary member: undefined and null are null; anything else is converted to a number,
/// which must be finite (WebIDL `double`).
fn nullable_double(v: pyro_js::Value<'_>) -> JsResult<Option<f64>> {
    if v.is_nullish() {
        return Ok(None);
    }
    let n = v.to_number()?;
    if !n.is_finite() {
        return Err(JsError::Type("The provided double value is non-finite.".into()));
    }
    Ok(Some(n))
}

/// `DeviceMotionEventAccelerationInit` / `DeviceMotionEventRotationRateInit` member `member` of `init`: absent
/// (undefined) is no object; null or an object is a dictionary whose `names` members are `double?`.
fn init_triplet<'s>(init: Object<'s>, member: &'static str, names: [&'static str; 3]) -> JsResult<Option<[Option<f64>; 3]>> {
    let value = init.get_atom(member)?;
    if value.is_undefined() {
        return Ok(None);
    }
    let mut out = [None; 3];
    if let Some(dictionary) = value.as_object() {
        for (i, name) in names.iter().enumerate() {
            out[i] = nullable_double(dictionary.get_atom(name)?)?;
        }
    } else if !value.is_null() {
        return Err(JsError::Type(format!("The provided value for '{member}' is not an object.").into()));
    }
    Ok(Some(out))
}

fn fill_device_motion<'s>(_: &Scope<'s>, f: &mut EventFields, init: Option<Object<'s>>) -> JsResult<()> {
    let Some(init) = init else { return Ok(()) };
    // Dictionary members in lexicographic order.
    f.device_motion.acceleration = init_triplet(init, "acceleration", ["x", "y", "z"])?;
    f.device_motion.gravity = init_triplet(init, "accelerationIncludingGravity", ["x", "y", "z"])?;
    let interval = init.get_atom("interval")?;
    f.device_motion.interval = if interval.is_undefined() {
        0.0
    } else {
        let n = interval.to_number()?;
        if !n.is_finite() {
            return Err(JsError::Type("The provided double value is non-finite.".into()));
        }
        n
    };
    f.device_motion.rotation = init_triplet(init, "rotationRate", ["alpha", "beta", "gamma"])?;
    Ok(())
}

fn fill_device_orientation<'s>(_: &Scope<'s>, f: &mut EventFields, init: Option<Object<'s>>) -> JsResult<()> {
    let Some(init) = init else { return Ok(()) };
    f.device_absolute = init.get_atom("absolute")?.to_bool();
    f.device_orientation = [
        nullable_double(init.get_atom("alpha")?)?,
        nullable_double(init.get_atom("beta")?)?,
        nullable_double(init.get_atom("gamma")?)?,
    ];
    Ok(())
}

fn nullable_number<'s>(s: &Scope<'s>, v: Option<f64>) -> pyro_js::Value<'s> {
    v.map_or(s.null(), |v| s.number(v))
}

/// The values of one of the three object members of a `DeviceMotionEvent` and the object made for it.
type MotionMember<'a> = (&'a mut Option<[Option<f64>; 3]>, &'a mut Option<Persistent>);

/// `DeviceMotionEventAcceleration` and `DeviceMotionEventRotationRate` objects of an event: made on the first read
/// of the member that has them and returned by every later one (`[SameObject]`, as in Chrome).
fn motion_triplet<'s, C: JsClass<Data = [Option<f64>; 3]>>(
    s: &Scope<'s>,
    e: &EventCore,
    member: for<'a> fn(&'a mut MotionFields) -> MotionMember<'a>,
) -> JsResult<pyro_js::Value<'s>> {
    let (values, cached) = {
        let mut fields = e.fields.borrow_mut();
        let (values, cached) = member(&mut fields.device_motion);
        (*values, cached.as_ref().map(|p| s.rehome(p.get(s))))
    };
    if let Some(cached) = cached {
        return Ok(cached);
    }
    let Some(values) = values else { return Ok(s.null()) };
    let object = s.wrap::<C>(values, None)?.value();
    let held = Persistent::new(s, object);
    let mut fields = e.fields.borrow_mut();
    *member(&mut fields.device_motion).1 = Some(held);
    Ok(object)
}

pub struct DeviceMotionEventAcceleration;
impl JsClass for DeviceMotionEventAcceleration {
    const NAME: &'static str = "DeviceMotionEventAcceleration";
    type Data = [Option<f64>; 3];
    type Parent = pyro_js::NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.getter("x", |s, d| Ok(nullable_number(s, d[0])));
        def.getter("y", |s, d| Ok(nullable_number(s, d[1])));
        def.getter("z", |s, d| Ok(nullable_number(s, d[2])));
    }
}

pub struct DeviceMotionEventRotationRate;
impl JsClass for DeviceMotionEventRotationRate {
    const NAME: &'static str = "DeviceMotionEventRotationRate";
    type Data = [Option<f64>; 3];
    type Parent = pyro_js::NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.getter("alpha", |s, d| Ok(nullable_number(s, d[0])));
        def.getter("beta", |s, d| Ok(nullable_number(s, d[1])));
        def.getter("gamma", |s, d| Ok(nullable_number(s, d[2])));
    }
}

pub struct DeviceMotionEvent;
impl JsClass for DeviceMotionEvent {
    const NAME: &'static str = "DeviceMotionEvent";
    type Data = EventData;
    type Parent = Event;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(1, |s, nt, a| {
            construct::<DeviceMotionEvent>(s, nt, a, EventInterface::DeviceMotionEvent, fill_device_motion)
        });
        def.getter("acceleration", |s, e| {
            motion_triplet::<DeviceMotionEventAcceleration>(s, e, |m| (&mut m.acceleration, &mut m.acceleration_object))
        });
        def.getter("accelerationIncludingGravity", |s, e| {
            motion_triplet::<DeviceMotionEventAcceleration>(s, e, |m| (&mut m.gravity, &mut m.gravity_object))
        });
        def.getter("rotationRate", |s, e| {
            motion_triplet::<DeviceMotionEventRotationRate>(s, e, |m| (&mut m.rotation, &mut m.rotation_object))
        });
        def.getter("interval", |s, e| Ok(s.number(e.fields.borrow().device_motion.interval)));
        // Device Orientation "request permission to use motion and orientation events": accelerometer and gyroscope.
        def.static_method("requestPermission", 0, |s, _a| {
            crate::sensors::request_permission(s, &["accelerometer", "gyroscope"])
        });
    }
}

pub struct DeviceOrientationEvent;
impl JsClass for DeviceOrientationEvent {
    const NAME: &'static str = "DeviceOrientationEvent";
    type Data = EventData;
    type Parent = Event;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(1, |s, nt, a| {
            construct::<DeviceOrientationEvent>(s, nt, a, EventInterface::DeviceOrientationEvent, fill_device_orientation)
        });
        def.getter("alpha", |s, e| Ok(nullable_number(s, e.fields.borrow().device_orientation[0])));
        def.getter("beta", |s, e| Ok(nullable_number(s, e.fields.borrow().device_orientation[1])));
        def.getter("gamma", |s, e| Ok(nullable_number(s, e.fields.borrow().device_orientation[2])));
        def.getter("absolute", |s, e| Ok(s.boolean(e.fields.borrow().device_absolute)));
        // `requestPermission(absolute)`: the absolute orientation also needs the magnetometer.
        def.static_method("requestPermission", 0, |s, a| {
            let names: &[&str] = if a.get(0).to_bool() { &["accelerometer", "gyroscope", "magnetometer"] } else { &["accelerometer", "gyroscope"] };
            crate::sensors::request_permission(s, names)
        });
    }
}

pub struct FocusEvent;
impl JsClass for FocusEvent {
    const NAME: &'static str = "FocusEvent";
    type Data = EventData;
    type Parent = UiEvent;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(1, |s, nt, a| construct::<FocusEvent>(s, nt, a, EventInterface::FocusEvent, fill_focus));
        def.getter("relatedTarget", |s, e| {
            let (local, doc_ref) = {
                let f = e.fields.borrow();
                (f.related_target, f.related_target_doc.clone())
            };
            if let Some((doc_weak, rk)) = doc_ref {
                if let Some(doc_page) = doc_weak.upgrade().filter(|p| !p.is_disposed()) {
                    let connected = doc_page
                        .dom
                        .borrow()
                        .key_node(rk)
                        .is_some_and(|n| doc_page.dom.borrow().is_connected(n).unwrap_or(false));
                    if connected {
                        return target_value(s, &doc_page, Some(rk));
                    }
                }
                return Ok(s.null());
            }
            target_value(s, &e.page, local)
        });
    }
}

fn modifier_state(f: &EventFields, key: &str) -> bool {
    match key {
        "Control" => f.ctrl_key,
        "Shift" => f.shift_key,
        "Alt" => f.alt_key,
        "Meta" => f.meta_key,
        _ => EXTRA_MODIFIERS.iter().position(|(_, k)| *k == key).is_some_and(|bit| f.extra_modifiers & (1 << bit) != 0),
    }
}

/// CSSOM View `offsetX`/`offsetY`: the event's position relative to the
/// padding edge of its target (the retargeted one a listener sees), or its
/// page position while it has no rendered target element.
fn mouse_offset(e: &EventData) -> (f64, f64) {
    let (x, y, non_pointing_click) = {
        let f = e.fields.borrow();
        let st = e.state.borrow();
        let npc = st.is_trusted
            && e.iface == EventInterface::PointerEvent
            && f.pointer_id == -1
            && f.pointer_type.is_empty()
            && f.client_x == 0.0
            && f.client_y == 0.0;
        (f.client_x, f.client_y, npc)
    };
    if non_pointing_click {
        return (0.0, 0.0);
    }
    let target = e.state.borrow().target;
    let layout = e.page.layout();
    let (scroll_x, scroll_y) = (f64::from(layout.scroll_x()), f64::from(layout.scroll_y()));
    let dom = e.page.dom.borrow();
    let Some(el) = target.and_then(|key| dom.key_node(key)).filter(|&node| dom.element(node).is_ok()) else {
        return (x + scroll_x, y + scroll_y);
    };
    if !layout.is_visible(&dom, el) {
        return (x + scroll_x, y + scroll_y);
    }
    // CSSOM View: inside an `<svg>`, the position is relative to the outermost `<svg>` (a shape or
    // text has no CSS box of its own; a `<foreignObject>`'s HTML content begins again; WPT cssom-view
    // `mouseEvent-offsetXY-svg`).
    let is_svg = |node| dom.element(node).is_ok_and(|e| e.name.ns == markup5ever::ns!(svg));
    let mut el = el;
    if is_svg(el) {
        while let Some(parent) = dom.parent_element(el).ok().flatten() {
            if !is_svg(parent) || dom.element(el).is_ok_and(|e| &*e.name.local == "foreignObject") {
                break;
            }
            el = parent;
        }
    } else {
        // Non-replaced inline elements have no block padding box of their own; offsetX/Y are
        // relative to the nearest non-inline containing ancestor's padding edge.
        let is_replaced = |node| {
            dom.element(node).is_ok_and(|e| {
                e.name.ns != markup5ever::ns!(html)
                    || matches!(
                        &*e.name.local,
                        "img" | "input" | "textarea" | "select" | "button" | "canvas" | "video" | "audio" | "iframe" | "embed" | "object"
                    )
            })
        };
        while !is_replaced(el)
            && layout.style().computed(&dom, el).is_some_and(|s| s.box_kind == pyro_dom::style::BoxKind::Inline)
        {
            let parent = dom
                .parent_element(el)
                .ok()
                .flatten()
                .or_else(|| dom.parent(el).ok().flatten().and_then(|p| dom.fragment_host(p).ok().flatten()));
            let Some(p) = parent else { break };
            el = p;
        }
    }
    let rect = layout.bounding_client_rect(&dom, el);
    (x - rect.left() - layout.client_left(&dom, el), y - rect.top() - layout.client_top(&dom, el))
}

/// `pageX`/`pageY` (CSSOM View §10.1): `clientX`/`clientY` plus the initial containing block
/// scroll offset (`scrollX`/`scrollY`).
fn mouse_page(e: &EventData) -> (f64, f64) {
    let f = e.fields.borrow();
    let layout = e.page.layout();
    (f.client_x + f64::from(layout.scroll_x()), f.client_y + f64::from(layout.scroll_y()))
}

/// Legacy `layerX`/`layerY` (Chrome, Firefox and Safari; UI Events issue 398): the event's position
/// relative to the top-left corner of the border box of the nearest layer of its target, as that
/// corner is laid out on the page (after every transform: a scaled or rotated layer's corner is
/// where it is drawn, and the point is not mapped back into the layer's own space), cut to an
/// integer. A target in no layer (the root layer: the page, with static, unclipped boxes) reads the
/// page position. A layer is what paints on its own in Blink: a positioned element, one with a
/// transform, filter, `contain: paint`, `will-change` of those, `opacity` below 1 or `isolation:
/// isolate`; measured against headless Chrome (an `overflow` box or a static flex item with a
/// `z-index` is not one).
fn mouse_layer(e: &EventData) -> (f64, f64) {
    let (x, y) = {
        let f = e.fields.borrow();
        (f.client_x, f.client_y)
    };
    let target = e.state.borrow().target;
    let layout = e.page.layout();
    let dom = e.page.dom.borrow();
    let mut node = target.and_then(|key| dom.key_node(key)).filter(|&node| dom.element(node).is_ok());
    while let Some(el) = node {
        let layer = layout.style().computed(&dom, el).is_some_and(|c| c.contains_absolute || c.translucent || c.isolated);
        if layer {
            if let Some(quad) = layout.box_quads(&dom, el) {
                return ((x - quad.border[0]).trunc(), (y - quad.border[1]).trunc());
            }
        }
        node = dom.parent_element(el).ok().flatten();
    }
    mouse_page(e)
}

pub struct MouseEvent;
impl JsClass for MouseEvent {
    const NAME: &'static str = "MouseEvent";
    type Data = EventData;
    type Parent = UiEvent;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(1, |s, nt, a| construct::<MouseEvent>(s, nt, a, EventInterface::MouseEvent, fill_mouse));
        def.getter("screenX", |s, e| Ok(s.number(e.fields.borrow().screen_x)));
        def.getter("screenY", |s, e| Ok(s.number(e.fields.borrow().screen_y)));
        def.getter("clientX", |s, e| Ok(s.number(e.fields.borrow().client_x)));
        def.getter("clientY", |s, e| Ok(s.number(e.fields.borrow().client_y)));
        def.getter("x", |s, e| Ok(s.number(e.fields.borrow().client_x)));
        def.getter("y", |s, e| Ok(s.number(e.fields.borrow().client_y)));
        def.getter("pageX", |s, e| Ok(s.number(mouse_page(e).0)));
        def.getter("pageY", |s, e| Ok(s.number(mouse_page(e).1)));
        def.getter("layerX", |s, e| Ok(s.number(mouse_layer(e).0)));
        def.getter("layerY", |s, e| Ok(s.number(mouse_layer(e).1)));
        def.getter("offsetX", |s, e| Ok(s.number(mouse_offset(e).0)));
        def.getter("offsetY", |s, e| Ok(s.number(mouse_offset(e).1)));
        def.getter("movementX", |s, e| Ok(s.number(e.fields.borrow().movement_x)));
        def.getter("movementY", |s, e| Ok(s.number(e.fields.borrow().movement_y)));
        def.getter("ctrlKey", |s, e| Ok(s.boolean(e.fields.borrow().ctrl_key)));
        def.getter("shiftKey", |s, e| Ok(s.boolean(e.fields.borrow().shift_key)));
        def.getter("altKey", |s, e| Ok(s.boolean(e.fields.borrow().alt_key)));
        def.getter("metaKey", |s, e| Ok(s.boolean(e.fields.borrow().meta_key)));
        def.pure_method("getModifierState", 1, |s, e, a| {
            let k = arg_string(&a, 0, "getModifierState")?;
            Ok(s.boolean(modifier_state(&e.fields.borrow(), &k)))
        });
        def.getter("button", |s, e| Ok(s.number(e.fields.borrow().button as f64)));
        def.getter("buttons", |s, e| Ok(s.number(e.fields.borrow().buttons as f64)));
        def.getter("relatedTarget", |s, e| {
            let (local, doc_ref) = {
                let f = e.fields.borrow();
                (f.related_target, f.related_target_doc.clone())
            };
            if let Some((doc_weak, rk)) = doc_ref {
                if let Some(doc_page) = doc_weak.upgrade().filter(|p| !p.is_disposed()) {
                    let connected = doc_page
                        .dom
                        .borrow()
                        .key_node(rk)
                        .is_some_and(|n| doc_page.dom.borrow().is_connected(n).unwrap_or(false));
                    if connected {
                        return target_value(s, &doc_page, Some(rk));
                    }
                }
                return Ok(s.null());
            }
            target_value(s, &e.page, local)
        });
        def.getter("fromElement", |s, e| {
            if e.iface == EventInterface::PointerEvent {
                return Ok(s.null());
            }
            let st = e.state.borrow();
            let k = match st.ty.as_str() {
                "mouseout" | "mouseleave" => st.target,
                "mouseover" | "mouseenter" => e.fields.borrow().related_target,
                _ => None,
            };
            drop(st);
            let k = k.filter(|key| e.page.dom.borrow().key_node(*key).is_some());
            target_value(s, &e.page, k)
        });
        def.getter("toElement", |s, e| {
            if e.iface == EventInterface::PointerEvent {
                return Ok(s.null());
            }
            let st = e.state.borrow();
            let k = match st.ty.as_str() {
                "mouseout" | "mouseleave" => e.fields.borrow().related_target,
                "mouseover" | "mouseenter" => st.target,
                _ => None,
            };
            drop(st);
            let k = k.filter(|key| e.page.dom.borrow().key_node(*key).is_some());
            target_value(s, &e.page, k)
        });
        def.pure_method("getModifierState", 1, |s, e, a| {
            let k = arg_string(&a, 0, "getModifierState")?;
            Ok(s.boolean(modifier_state(&e.fields.borrow(), &k)))
        });
        // https://w3c.github.io/uievents/#idl-mouseevent-initializers
        def.method("initMouseEvent", 1, |s, e, a| {
            let ty = arg_string(&a, 0, "MouseEvent.initMouseEvent")?;
            if e.state.borrow().dispatching {
                return Ok(s.undefined());
            }
            init_ui_event(s, e, &ty, &a)?;
            let related = init_target(s, a.get(14));
            let mut f = e.fields.borrow_mut();
            f.screen_x = init_num(&a, 5)?;
            f.screen_y = init_num(&a, 6)?;
            f.client_x = init_num(&a, 7)?;
            f.client_y = init_num(&a, 8)?;
            f.ctrl_key = a.get(9).to_bool();
            f.alt_key = a.get(10).to_bool();
            f.shift_key = a.get(11).to_bool();
            f.meta_key = a.get(12).to_bool();
            f.button = init_num(&a, 13)? as i16;
            f.related_target = related;
            drop(f);
            e.refresh_wrappers();
            Ok(s.undefined())
        });
    }
}

pub struct PointerEvent;
impl JsClass for PointerEvent {
    const NAME: &'static str = "PointerEvent";
    type Data = EventData;
    type Parent = MouseEvent;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(1, |s, nt, a| construct::<PointerEvent>(s, nt, a, EventInterface::PointerEvent, fill_pointer));
        def.getter("pointerId", |s, e| Ok(s.number(e.fields.borrow().pointer_id as f64)));
        def.getter("width", |s, e| Ok(s.number(e.fields.borrow().width)));
        def.getter("height", |s, e| Ok(s.number(e.fields.borrow().height)));
        def.getter("pressure", |s, e| Ok(s.number(e.fields.borrow().pressure)));
        def.getter("tangentialPressure", |s, e| Ok(s.number(e.fields.borrow().tangential_pressure)));
        def.getter("tiltX", |s, e| Ok(s.number(e.fields.borrow().tilt_x)));
        def.getter("tiltY", |s, e| Ok(s.number(e.fields.borrow().tilt_y)));
        def.getter("twist", |s, e| Ok(s.number(e.fields.borrow().twist)));
        def.getter("altitudeAngle", |s, e| {
            Ok(s.number(e.fields.borrow().altitude_angle.unwrap_or(std::f64::consts::FRAC_PI_2)))
        });
        def.getter("azimuthAngle", |s, e| Ok(s.number(e.fields.borrow().azimuth_angle)));
        def.getter("persistentDeviceId", |s, e| Ok(s.number(e.fields.borrow().persistent_device_id)));
        def.getter("pointerType", |s, e| Ok(s.string(&e.fields.borrow().pointer_type)));
        def.getter("isPrimary", |s, e| Ok(s.boolean(e.fields.borrow().is_primary)));
        // Pointer Events "coalesced events": a trusted pointermove/pointerrawupdate carries the
        // input events that make it up. The input layer delivers one event per move here, so the
        // list is that one event (as it was dispatched: not bubbling, not cancelable, the same
        // target), made when first asked for so a later redispatch keeps it.
        def.method("getCoalescedEvents", 0, |s, e, _a| {
            if matches!(&*e.state.borrow().ty, "pointermove" | "pointerrawupdate") {
                let own = {
                    let (st, f) = (e.state.borrow(), e.fields.borrow());
                    st.is_trusted && !f.coalesced_made && f.coalesced_events.is_empty()
                };
                if own {
                    let entry = coalesced_entry(e);
                    let wrapped = wrap_event(s, &entry)?;
                    let mut f = e.fields.borrow_mut();
                    f.coalesced_made = true;
                    f.coalesced_events.push(Persistent::new(s, wrapped.value()));
                }
            }
            let events: Vec<Value<'_>> = e.fields.borrow().coalesced_events.iter().map(|p| p.get(s)).collect();
            Ok(s.array(&events)?.value())
        });
        def.pure_method("getPredictedEvents", 0, |s, e, _a| {
            let events: Vec<Value<'_>> = e.fields.borrow().predicted_events.iter().map(|p| p.get(s)).collect();
            Ok(s.array(&events)?.value())
        });
    }
}

/// The entry of a trusted pointer event's coalesced list: a copy of the event as the input layer
/// delivered it, with no list of its own.
fn coalesced_entry(e: &EventData) -> EventData {
    let (ty, time_stamp, target) = {
        let st = e.state.borrow();
        (st.ty.to_string(), st.time_stamp, st.target)
    };
    let entry = EventCore::trusted(&e.page, EventInterface::PointerEvent, &ty, false, false);
    {
        let mut st = entry.state.borrow_mut();
        st.time_stamp = time_stamp;
        st.target = target;
        st.composed = e.state.borrow().composed;
    }
    {
        let (mut f, o) = (entry.fields.borrow_mut(), e.fields.borrow());
        f.detail = o.detail;
        f.screen_x = o.screen_x;
        f.screen_y = o.screen_y;
        f.client_x = o.client_x;
        f.client_y = o.client_y;
        (f.ctrl_key, f.shift_key, f.alt_key, f.meta_key) = (o.ctrl_key, o.shift_key, o.alt_key, o.meta_key);
        f.extra_modifiers = o.extra_modifiers;
        f.button = o.button;
        f.buttons = o.buttons;
        f.related_target = o.related_target;
        f.related_target_doc = o.related_target_doc.clone();
        f.pointer_id = o.pointer_id;
        f.pointer_type = o.pointer_type.clone();
        f.is_primary = o.is_primary;
        f.width = o.width;
        f.height = o.height;
        f.pressure = o.pressure;
        f.tangential_pressure = o.tangential_pressure;
        f.tilt_x = o.tilt_x;
        f.tilt_y = o.tilt_y;
        f.twist = o.twist;
        f.altitude_angle = o.altitude_angle;
        f.azimuth_angle = o.azimuth_angle;
        f.persistent_device_id = o.persistent_device_id;
        f.movement_x = o.movement_x;
        f.movement_y = o.movement_y;
        f.coalesced_made = true;
    }
    entry
}

pub struct WheelEvent;
impl JsClass for WheelEvent {
    const NAME: &'static str = "WheelEvent";
    type Data = EventData;
    type Parent = MouseEvent;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(1, |s, nt, a| construct::<WheelEvent>(s, nt, a, EventInterface::WheelEvent, fill_wheel));
        def.constant("DOM_DELTA_PIXEL", 0.0);
        def.constant("DOM_DELTA_LINE", 1.0);
        def.constant("DOM_DELTA_PAGE", 2.0);
        def.getter("deltaX", |s, e| Ok(s.number(e.fields.borrow().delta_x)));
        def.getter("deltaY", |s, e| Ok(s.number(e.fields.borrow().delta_y)));
        def.getter("deltaZ", |s, e| Ok(s.number(e.fields.borrow().delta_z)));
        def.getter("deltaMode", |s, e| Ok(s.number(e.fields.borrow().delta_mode as f64)));
        def.getter("momentum", |s, e| Ok(s.boolean(e.fields.borrow().momentum)));
    }
}

pub struct DragEvent;
impl JsClass for DragEvent {
    const NAME: &'static str = "DragEvent";
    type Data = EventData;
    type Parent = MouseEvent;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(1, |s, nt, a| {
            let init = a.get(1).as_object();
            let wrapper = construct::<DragEvent>(s, nt, a, EventInterface::DragEvent, fill_mouse)?;
            // The dictionary getter may reenter JS or force GC. Root only for
            // construction, then keep the value on the event's traced wrapper.
            let _root = Persistent::new(s, wrapper.value());
            let value = match init {
                Some(init) => init.get_atom("dataTransfer")?,
                None => s.null(),
            };
            if !value.is_nullish() {
                let transfer_root = Persistent::new(s, value);
                let transfer = s.unwrap::<crate::data_transfer::DataTransfer>(value).ok_or_else(|| {
                    JsError::Type(
                        "Failed to construct 'DragEvent': member dataTransfer is not of type DataTransfer.".into(),
                    )
                })?;
                let reference = transfer.reference.clone();
                s.set_hidden(wrapper, "__lpEventDataTransfer", transfer_root.get(s))?;
                s.unwrap::<DragEvent>(wrapper.value()).expect("new event").fields.borrow_mut().data_transfer =
                    Some(reference);
            }
            Ok(wrapper)
        });
        def.getter("dataTransfer", |s, e| {
            let reference = e.fields.borrow().data_transfer.clone();
            Ok(match reference {
                Some(reference) => reference.get(s)?.value(),
                None => s.null(),
            })
        });
    }
}

pub struct KeyboardEvent;
impl JsClass for KeyboardEvent {
    const NAME: &'static str = "KeyboardEvent";
    type Data = EventData;
    type Parent = UiEvent;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(1, |s, nt, a| {
            construct::<KeyboardEvent>(s, nt, a, EventInterface::KeyboardEvent, fill_keyboard)
        });
        def.constant("DOM_KEY_LOCATION_STANDARD", 0.0);
        def.constant("DOM_KEY_LOCATION_LEFT", 1.0);
        def.constant("DOM_KEY_LOCATION_RIGHT", 2.0);
        def.constant("DOM_KEY_LOCATION_NUMPAD", 3.0);
        def.getter("key", |s, e| Ok(s.string(&e.fields.borrow().key)));
        def.getter("code", |s, e| Ok(s.string(&e.fields.borrow().code)));
        def.getter("location", |s, e| Ok(s.number(e.fields.borrow().location as f64)));
        def.getter("repeat", |s, e| Ok(s.boolean(e.fields.borrow().repeat)));
        def.getter("isComposing", |s, e| Ok(s.boolean(e.fields.borrow().is_composing)));
        def.getter("keyCode", |s, e| Ok(s.number(e.fields.borrow().key_code as f64)));
        def.getter("charCode", |s, e| Ok(s.number(e.fields.borrow().char_code as f64)));
        def.getter("ctrlKey", |s, e| Ok(s.boolean(e.fields.borrow().ctrl_key)));
        def.getter("shiftKey", |s, e| Ok(s.boolean(e.fields.borrow().shift_key)));
        def.getter("altKey", |s, e| Ok(s.boolean(e.fields.borrow().alt_key)));
        def.getter("metaKey", |s, e| Ok(s.boolean(e.fields.borrow().meta_key)));
        def.pure_method("getModifierState", 1, |s, e, a| {
            let k = arg_string(&a, 0, "getModifierState")?;
            Ok(s.boolean(modifier_state(&e.fields.borrow(), &k)))
        });
        def.pure_method("getModifierState", 1, |s, e, a| {
            let k = arg_string(&a, 0, "getModifierState")?;
            Ok(s.boolean(modifier_state(&e.fields.borrow(), &k)))
        });
        // https://w3c.github.io/uievents/#idl-keyboardevent-initializers
        def.method("initKeyboardEvent", 1, |s, e, a| {
            let ty = arg_string(&a, 0, "KeyboardEvent.initKeyboardEvent")?;
            if e.state.borrow().dispatching {
                return Ok(s.undefined());
            }
            init_event_state(e, &ty, a.get(1).to_bool(), a.get(2).to_bool());
            let view = view_value(s, a.get(3))?;
            let key = if a.get(4).is_undefined() { String::new() } else { dom_string(a.get(4))? };
            let mut f = e.fields.borrow_mut();
            f.view = view;
            f.detail = 0.0;
            f.key = key;
            f.location = init_num(&a, 5)? as u32;
            f.ctrl_key = a.get(6).to_bool();
            f.alt_key = a.get(7).to_bool();
            f.shift_key = a.get(8).to_bool();
            f.meta_key = a.get(9).to_bool();
            drop(f);
            e.refresh_wrappers();
            Ok(s.undefined())
        });
    }
}

pub struct InputEvent;
impl JsClass for InputEvent {
    const NAME: &'static str = "InputEvent";
    type Data = EventData;
    type Parent = UiEvent;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(1, |s, nt, a| construct::<InputEvent>(s, nt, a, EventInterface::InputEvent, fill_input));
        def.getter("data", |s, e| Ok(e.fields.borrow().data.as_deref().map_or(s.null(), |d| s.string(d))));
        def.getter("inputType", |s, e| Ok(s.string(&e.fields.borrow().input_type)));
        def.getter("isComposing", |s, e| Ok(s.boolean(e.fields.borrow().is_composing)));
        // Set on paste and insertHTML in editable content.
        def.getter("dataTransfer", |s, e| {
            let reference = e.fields.borrow().data_transfer.clone();
            Ok(match reference {
                Some(reference) => reference.get(s)?.value(),
                None => s.null(),
            })
        });
        def.method("getTargetRanges", 0, |s, e, _a| {
            let fields = e.fields.borrow();
            if let Some((host, range)) = fields.editing_range.as_deref() {
                // The dispatch path retargets the editing host at shadow boundaries.
                // Later DOM mutations must not hide the snapshot from a listener
                // on the original path or expose it to a retargeted ancestor.
                let state = e.state.borrow();
                if state.target == Some(*host) {
                    let (start, end) = range.points();
                    let data = crate::range::StaticRangeData::from_points(&e.page, start, end)?;
                    let range = s.wrap::<crate::range::StaticRange>(data, None)?;
                    return Ok(s.array(&[range.value()])?.value());
                }
            }
            if !fields.target_ranges.is_empty() {
                let current_target = e.state.borrow().current_target;
                let mut out = Vec::with_capacity(fields.target_ranges.len());
                for owner in &fields.target_ranges {
                    let (start, end) = (owner.live.start(), owner.live.end());
                    if let Some(ct) = current_target {
                        let dom = owner.page.dom.borrow();
                        let visible = |node: pyro_dom::NodeId| {
                            let key = TargetKey::Node(node.index());
                            dom.retarget_live(key, ct) == key
                        };
                        if !visible(start.0) || !visible(end.0) {
                            continue;
                        }
                    }
                    let data = crate::range::StaticRangeData::from_points(&owner.page, start, end)?;
                    out.push(s.wrap::<crate::range::StaticRange>(data, None)?.value());
                }
                return Ok(s.array(&out)?.value());
            }
            Ok(s.array(&[])?.value())
        });
    }
}

/// Gamepad API `GamepadEvent`: `new GamepadEvent(type, {gamepad})`. Nothing here can make a
/// `Gamepad` (no device is ever connected and `navigator.getGamepads` does not exist), so the only
/// `gamepad` a page can supply is null, as `GamepadEventInit.gamepad` is a nullable `Gamepad`; any
/// other value fails the conversion as Chrome's does ("Failed to convert value to 'Gamepad'").
pub struct GamepadEvent;
impl JsClass for GamepadEvent {
    const NAME: &'static str = "GamepadEvent";
    type Data = EventData;
    type Parent = Event;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(1, |s, nt, a| {
            construct::<GamepadEvent>(s, nt, a, EventInterface::GamepadEvent, fill_gamepad)
        });
        def.getter("gamepad", |s, _e| Ok(s.null()));
    }
}

fn fill_gamepad<'s>(s: &Scope<'s>, _: &mut EventFields, init: Option<Object<'s>>) -> JsResult<()> {
    if let Some(o) = init {
        let gp = o.get_atom("gamepad")?;
        if !gp.is_nullish() && s.unwrap::<crate::gamepad::Gamepad>(gp).is_none() {
            return Err(JsError::Type(
                "Failed to construct 'GamepadEvent': Failed to read the 'gamepad' property from 'GamepadEventInit': Failed to convert value to 'Gamepad'."
                    .into(),
            ));
        }
    }
    Ok(())
}

pub struct CompositionEvent;
impl JsClass for CompositionEvent {
    const NAME: &'static str = "CompositionEvent";
    type Data = EventData;
    type Parent = UiEvent;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(1, |s, nt, a| {
            construct::<CompositionEvent>(s, nt, a, EventInterface::CompositionEvent, fill_input)
        });
        def.getter("data", |s, e| Ok(s.string(e.fields.borrow().data.as_deref().unwrap_or(""))));
        // https://w3c.github.io/uievents/#idl-compositionevent-initializers
        def.method("initCompositionEvent", 1, |s, e, a| {
            let ty = arg_string(&a, 0, "CompositionEvent.initCompositionEvent")?;
            if e.state.borrow().dispatching {
                return Ok(s.undefined());
            }
            init_event_state(e, &ty, a.get(1).to_bool(), a.get(2).to_bool());
            let view = view_value(s, a.get(3))?;
            let data = if a.get(4).is_undefined() { String::new() } else { dom_string(a.get(4))? };
            let mut f = e.fields.borrow_mut();
            f.view = view;
            f.detail = 0.0;
            f.data = Some(data);
            drop(f);
            e.refresh_wrappers();
            Ok(s.undefined())
        });
    }
}

pub struct ProgressEvent;
impl JsClass for ProgressEvent {
    const NAME: &'static str = "ProgressEvent";
    type Data = EventData;
    type Parent = Event;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(1, |s, nt, a| {
            construct::<ProgressEvent>(s, nt, a, EventInterface::ProgressEvent, fill_progress)
        });
        def.getter("lengthComputable", |s, e| Ok(s.boolean(e.fields.borrow().length_computable)));
        def.getter("loaded", |s, e| Ok(s.number(e.fields.borrow().loaded)));
        def.getter("total", |s, e| Ok(s.number(e.fields.borrow().total)));
    }
}

pub struct ErrorEvent;
impl JsClass for ErrorEvent {
    const NAME: &'static str = "ErrorEvent";
    type Data = EventData;
    type Parent = Event;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(1, |s, nt, a| construct::<ErrorEvent>(s, nt, a, EventInterface::ErrorEvent, fill_error));
        def.getter("message", |s, e| Ok(s.string(&e.fields.borrow().message)));
        def.getter("filename", |s, e| Ok(s.string(&e.fields.borrow().filename)));
        def.getter("lineno", |s, e| Ok(s.number(e.fields.borrow().lineno as f64)));
        def.getter("colno", |s, e| Ok(s.number(e.fields.borrow().colno as f64)));
        def.getter("error", |s, e| Ok(e.fields.borrow().error.as_ref().map_or(s.undefined(), |p| p.get(s))));
    }
}

pub struct PromiseRejectionEvent;
impl JsClass for PromiseRejectionEvent {
    const NAME: &'static str = "PromiseRejectionEvent";
    type Data = EventData;
    type Parent = Event;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(2, |s, nt, a| {
            construct::<PromiseRejectionEvent>(s, nt, a, EventInterface::PromiseRejectionEvent, fill_promise_rejection)
        });
        def.getter("promise", |s, e| Ok(e.fields.borrow().promise.as_ref().map_or(s.undefined(), |p| p.get(s))));
        def.getter("reason", |s, e| Ok(e.fields.borrow().reason.as_ref().map_or(s.undefined(), |p| p.get(s))));
    }
}

fn fill_promise_rejection<'s>(s: &Scope<'s>, fields: &mut EventFields, init: Option<Object<'s>>) -> JsResult<()> {
    let init = init.ok_or_else(|| JsError::Type("PromiseRejectionEvent requires a promise".into()))?;
    let promise = init.get_atom("promise")?;
    if promise.as_object().is_none() {
        return Err(JsError::Type("PromiseRejectionEvent promise must be an object".into()));
    }
    fields.promise = Some(Persistent::new(s, promise));
    fields.reason = Some(Persistent::new(s, init.get_atom("reason")?));
    Ok(())
}

pub(crate) fn dispatch_unhandled_rejection<'s>(
    s: &Scope<'s>,
    promise: pyro_js::Value<'s>,
    reason: pyro_js::Value<'s>,
) -> JsResult<bool> {
    let page = page_of(s)?;
    if page.is_disposed() {
        return Ok(false);
    }
    let Some(target) = page.window_target() else { return Ok(false) };
    let event = EventCore::trusted(&page, EventInterface::PromiseRejectionEvent, "unhandledrejection", false, true);
    {
        let mut fields = event.fields.borrow_mut();
        fields.promise = Some(Persistent::new(s, promise));
        fields.reason = Some(Persistent::new(s, reason));
    }
    Ok(!crate::target::fire(&page, target, &event))
}

/// HTML's promise rejection tracking for a window or worker realm (`pyro_js::RejectionHooks`,
/// used when JavaScriptCore has the tracker): `unhandledrejection` fires from a task queued at
/// the end of the microtask checkpoint that left the promise without a handler (a handler added
/// before the task runs takes the promise off the list), and `rejectionhandled` from a task
/// queued when a handler is added to a promise reported before.
pub(crate) const REJECTION_HOOKS: pyro_js::RejectionHooks = pyro_js::RejectionHooks {
    schedule_notify: schedule_rejection_notify,
    unhandled: dispatch_unhandled_rejection,
    handled: schedule_rejection_handled,
    is_muted: is_rejection_script_muted,
};

fn is_rejection_script_muted(s: &Scope<'_>) -> bool {
    let Ok(page) = page_of(s) else { return false };
    if !page.has_muted_scripts() {
        return false;
    }
    let Some((url, _, _)) = crate::csp::running_script_location(s) else { return false };
    page.script_errors_muted(&url)
}

/// The notification task of the promises a microtask checkpoint left without a handler. One
/// task serves the promises reported one after another with no other task queued between them
/// (HTML queues one task per checkpoint; a task queued in between keeps its place before the
/// later promises).
fn schedule_rejection_notify(s: &Scope<'_>, id: u64) {
    let Ok(page) = page_of(s) else { return };
    let realm_id = s.realm_id();
    {
        let batch = page.rejection_batch.borrow();
        if let Some((realm, seq, ids)) = &*batch {
            if *realm == realm_id && *seq == page.posted_tasks() {
                ids.borrow_mut().push(id);
                return;
            }
        }
    }
    let ids = Rc::new(RefCell::new(vec![id]));
    let realm = s.realm().downgrade();
    let weak_page = Rc::downgrade(&page);
    let task_ids = ids.clone();
    // (Recorded before the task is queued: without an event loop it runs at once.)
    *page.rejection_batch.borrow_mut() = Some((realm_id, page.posted_tasks().wrapping_add(1), ids));
    page.post_task(Box::new(move || {
        if let Some(page) = weak_page.upgrade() {
            let mut batch = page.rejection_batch.borrow_mut();
            if batch.as_ref().is_some_and(|(_, _, ids)| Rc::ptr_eq(ids, &task_ids)) {
                *batch = None;
            }
        }
        let ids = std::mem::take(&mut *task_ids.borrow_mut());
        let Some(realm) = realm.upgrade() else { return };
        for id in ids {
            let Ok(scope) = realm.scope() else { return };
            scope.notify_rejected_promise(id);
        }
    }));
}

/// (Called from inside promise internals: it only queues the task.)
fn schedule_rejection_handled(s: &Scope<'_>, promise: Persistent, reason: Persistent) {
    let Ok(page) = page_of(s) else { return };
    let realm = s.realm().downgrade();
    let weak_page = Rc::downgrade(&page);
    page.post_task(Box::new(move || {
        let (Some(realm), Some(page)) = (realm.upgrade(), weak_page.upgrade()) else { return };
        if page.is_disposed() || realm.scope().is_err() {
            return;
        }
        let Some(target) = page.window_target() else { return };
        let event = EventCore::trusted(&page, EventInterface::PromiseRejectionEvent, "rejectionhandled", false, false);
        {
            let mut fields = event.fields.borrow_mut();
            fields.promise = Some(promise);
            fields.reason = Some(reason);
        }
        crate::target::fire(&page, target, &event);
    }));
}

pub struct SubmitEvent;
impl JsClass for SubmitEvent {
    const NAME: &'static str = "SubmitEvent";
    type Data = EventData;
    type Parent = Event;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(1, |s, nt, a| construct::<SubmitEvent>(s, nt, a, EventInterface::SubmitEvent, fill_submit));
        def.getter("submitter", |s, e| {
            let k = e.fields.borrow().submitter;
            target_value(s, &e.page, k)
        });
        def.getter("agentInvoked", |s, e| Ok(s.boolean(e.fields.borrow().agent_invoked)));
        def.method("respondWith", 1, |s, e, a| {
            a.require(1, "SubmitEvent.respondWith")?;
            let (agent_invoked, already_responded, uuid) = {
                let f = e.fields.borrow();
                (f.agent_invoked, f.tool_responded, f.tool_exec_uuid)
            };
            let (dispatching, canceled) = {
                let st = e.state.borrow();
                (st.phase as u16 != 0, st.canceled)
            };
            if !agent_invoked || !dispatching || !canceled || already_responded {
                return Err(JsError::dom(
                    "InvalidStateError",
                    "Failed to execute 'respondWith' on 'SubmitEvent': respondWith() can only be called during a canceled agent-invoked submit event.",
                ));
            }
            e.fields.borrow_mut().tool_responded = true;
            if let Some(uuid) = uuid {
                crate::webmcp::declarative_respond_with(s, &e.page, uuid, a.get(0))?;
            }
            Ok(s.undefined())
        });
    }
}

/// HTML `FormDataEvent` (`formdata`, fired while a form's entry list is
/// constructed): `formData` is required in its init dictionary.
pub struct FormDataEvent;
impl JsClass for FormDataEvent {
    const NAME: &'static str = "FormDataEvent";
    type Data = EventData;
    type Parent = Event;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(2, |s, nt, a| {
            a.require(2, "FormDataEvent")?;
            construct::<FormDataEvent>(s, nt, a, EventInterface::FormDataEvent, fill_formdata)
        });
        def.getter("formData", |s, e| Ok(e.fields.borrow().form_data.as_ref().map_or(s.null(), |p| p.get(s))));
    }
}

fn fill_formdata<'s>(s: &Scope<'s>, f: &mut EventFields, init: Option<Object<'s>>) -> JsResult<()> {
    let data = match init {
        Some(o) => o.get_atom("formData")?,
        None => s.undefined(),
    };
    if s.unwrap::<crate::form_data::FormData>(data).is_none() {
        return Err(JsError::Type(
            "Failed to construct 'FormDataEvent': member formData is not of type 'FormData'.".into(),
        ));
    }
    f.form_data = Some(Persistent::new(s, data));
    Ok(())
}

/// `source` of a ToggleEventInit or CommandEventInit: an Element or null.
fn fill_source<'s>(s: &Scope<'s>, f: &mut EventFields, init: Option<Object<'s>>, iface: &str) -> JsResult<()> {
    let Some(o) = init else { return Ok(()) };
    let v = o.get_atom("source")?;
    if v.is_undefined() || v.is_null() {
        return Ok(());
    }
    let element = s.unwrap::<crate::node::Node>(v).filter(|n| n.page().dom.borrow().element(n.id).is_ok());
    match element {
        Some(n) => {
            // TargetKey is local to a DOM store. Documents in a browsing
            // context group share one, including ordinary same-origin frames.
            if !Rc::ptr_eq(&page_of(s)?.dom, &n.page().dom) {
                return Err(JsError::Type("node belongs to another page".into()));
            }
            f.submitter = Some(n.target.key);
            Ok(())
        }
        None => Err(JsError::Type(format!(
            "Failed to construct '{iface}': Failed to read the 'source' property from '{iface}Init': Failed to convert value to 'Element'."
        ).into())),
    }
}

fn fill_toggle<'s>(s: &Scope<'s>, f: &mut EventFields, init: Option<Object<'s>>) -> JsResult<()> {
    f.new_state = get_str(init, "newState")?;
    f.old_state = get_str(init, "oldState")?;
    fill_source(s, f, init, "ToggleEvent")
}

fn fill_command<'s>(s: &Scope<'s>, f: &mut EventFields, init: Option<Object<'s>>) -> JsResult<()> {
    f.command = get_str(init, "command")?;
    fill_source(s, f, init, "CommandEvent")
}

/// Outside dispatch, retargeting against null crosses every shadow root, as
/// does retargeting against the document. During dispatch use the listener's
/// current target, including capture listeners on non-bubbling events.
fn retargeted_source<'s>(s: &Scope<'s>, e: &EventData) -> JsResult<Value<'s>> {
    let observer = e.state.borrow().current_target.unwrap_or(TargetKey::Node(e.page.document().index()));
    let source = e.fields.borrow().submitter.map(|key| e.page.dom.borrow().retarget_live(key, observer));
    target_value(s, &e.page, source)
}

/// `ToggleEvent` (HTML): details, popover and dialog `beforetoggle` /
/// `toggle`.
pub struct ToggleEvent;
impl JsClass for ToggleEvent {
    const NAME: &'static str = "ToggleEvent";
    type Data = EventData;
    type Parent = Event;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(1, |s, nt, a| construct::<ToggleEvent>(s, nt, a, EventInterface::ToggleEvent, fill_toggle));
        def.getter("oldState", |s, e| Ok(s.string(&e.fields.borrow().old_state)));
        def.getter("newState", |s, e| Ok(s.string(&e.fields.borrow().new_state)));
        def.getter("source", retargeted_source);
    }
}

/// `CommandEvent` (HTML invokers): what a `commandfor` button asks of its
/// target.
pub struct CommandEvent;
impl JsClass for CommandEvent {
    const NAME: &'static str = "CommandEvent";
    type Data = EventData;
    type Parent = Event;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(1, |s, nt, a| construct::<CommandEvent>(s, nt, a, EventInterface::CommandEvent, fill_command));
        def.getter("command", |s, e| Ok(s.string(&e.fields.borrow().command)));
        def.getter("source", retargeted_source);
    }
}

/// CSS Containment `ContentVisibilityAutoStateChangeEvent`: fired at a
/// `content-visibility: auto` element when its contents start or stop
/// being skipped.
pub struct ContentVisibilityAutoStateChangeEvent;
impl JsClass for ContentVisibilityAutoStateChangeEvent {
    const NAME: &'static str = "ContentVisibilityAutoStateChangeEvent";
    type Data = EventData;
    type Parent = Event;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(1, |s, nt, a| {
            construct::<ContentVisibilityAutoStateChangeEvent>(
                s,
                nt,
                a,
                EventInterface::ContentVisibilityAutoStateChangeEvent,
                fill_cv_auto_state,
            )
        });
        def.getter("skipped", |s, e| Ok(s.boolean(e.fields.borrow().skipped)));
    }
}

fn fill_cv_auto_state<'s>(_: &Scope<'s>, f: &mut EventFields, init: Option<Object<'s>>) -> JsResult<()> {
    f.skipped = get_bool(init, "skipped")?;
    Ok(())
}

/// Event carrying the source element of an interest transition.
pub struct InterestEvent;
impl JsClass for InterestEvent {
    const NAME: &'static str = "InterestEvent";
    type Data = EventData;
    type Parent = Event;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(1, |s, nt, a| {
            construct::<InterestEvent>(s, nt, a, EventInterface::InterestEvent, |s, fields, init| {
                fill_source(s, fields, init, "InterestEvent")
            })
        });
        def.getter("source", retargeted_source);
    }
}

fn frozen_elements_array<'s>(s: &Scope<'s>, e: &EventData) -> JsResult<Value<'s>> {
    if let Some(array) = e.fields.borrow().changed_elements_array.as_ref() {
        return Ok(array.get(s));
    }
    let nodes = e.fields.borrow().changed_elements.clone();
    let mut values = Vec::with_capacity(nodes.len());
    for node in nodes {
        // A changed element can be gone by the time the array is read.
        if let Ok(o) = crate::node::wrap_node(s, &e.page, node) {
            values.push(o.value());
        }
    }
    let array = s.frozen_array(&values)?;
    e.fields.borrow_mut().changed_elements_array = Some(Persistent::new(s, array));
    Ok(array)
}

/// HTML-in-Canvas `CanvasPaintEvent`: the `paint` event of a
/// `<canvas content=drawable>`, with the drawable elements that changed.
pub struct CanvasPaintEvent;
impl JsClass for CanvasPaintEvent {
    const NAME: &'static str = "CanvasPaintEvent";
    type Data = EventData;
    type Parent = Event;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(1, |s, nt, a| {
            construct::<CanvasPaintEvent>(s, nt, a, EventInterface::CanvasPaintEvent, fill_canvas_paint)
        });
        // [SameObject] FrozenArray<Element>.
        def.getter("changedElements", |s, e| frozen_elements_array(s, e));
    }
}

/// HTML-in-Canvas `ElementGeometryUpdateEvent`: the `elementgeometryupdate`
/// event of a placeholder `<canvas>` when its `OffscreenCanvas` updates or clears
/// element geometry.
pub struct ElementGeometryUpdateEvent;
impl JsClass for ElementGeometryUpdateEvent {
    const NAME: &'static str = "ElementGeometryUpdateEvent";
    type Data = EventData;
    type Parent = Event;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(1, |s, nt, a| {
            construct::<ElementGeometryUpdateEvent>(
                s,
                nt,
                a,
                EventInterface::ElementGeometryUpdateEvent,
                fill_element_geometry_update,
            )
        });
        // [SameObject] FrozenArray<Element>.
        def.getter("elements", |s, e| frozen_elements_array(s, e));
    }
}

/// `SnapEvent` (CSS Scroll Snap 2 § 5): the boxes a scroller snaps to on its block and inline
/// axes, of `scrollsnapchange` and `scrollsnapchanging`.
pub struct SnapEvent;
impl JsClass for SnapEvent {
    const NAME: &'static str = "SnapEvent";
    type Data = EventData;
    type Parent = Event;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(1, |s, nt, a| construct::<SnapEvent>(s, nt, a, EventInterface::SnapEvent, fill_snap));
        def.getter("snapTargetBlock", |s, e| snap_target(s, e, 0));
        def.getter("snapTargetInline", |s, e| snap_target(s, e, 1));
    }
}

fn snap_target<'s>(s: &Scope<'s>, e: &EventData, axis: usize) -> JsResult<Value<'s>> {
    let target = e.fields.borrow().snap_targets[axis];
    match target {
        Some(id) => Ok(crate::node::wrap_node(s, &e.page, id)?.value()),
        None => Ok(s.null()),
    }
}

/// Holds the snap targets `targets` (block, inline) in the event fields `f`.
pub(crate) fn set_snap_targets(page: &Rc<PageDom>, f: &mut EventFields, targets: [Option<NodeId>; 2]) {
    f.snap_targets = targets;
    f.snap_holds =
        targets.into_iter().flatten().filter_map(|id| crate::collections::NodeHold::new(page, id).ok()).collect();
}

/// `snapTargetBlock` / `snapTargetInline` of a SnapEventInit: a Node or null.
fn fill_snap<'s>(s: &Scope<'s>, f: &mut EventFields, init: Option<Object<'s>>) -> JsResult<()> {
    let Some(o) = init else { return Ok(()) };
    let page = page_of(s)?;
    let mut targets = [None; 2];
    for (axis, name) in [(0, "snapTargetBlock"), (1, "snapTargetInline")] {
        let v = o.get_atom(name)?;
        if v.is_undefined() || v.is_null() {
            continue;
        }
        match s.unwrap::<crate::node::Node>(v) {
            Some(n) if Rc::ptr_eq(&page.dom, &n.page().dom) => targets[axis] = Some(n.id),
            _ => {
                return Err(JsError::Type(
                    format!(
                        "Failed to construct 'SnapEvent': Failed to read the '{name}' property from 'SnapEventInit': Failed to convert value to 'Node'."
                    )
                    .into(),
                ))
            }
        }
    }
    set_snap_targets(&page, f, targets);
    Ok(())
}

fn fill_elements_list<'s>(
    s: &Scope<'s>,
    f: &mut EventFields,
    init: Option<Object<'s>>,
    event_name: &str,
    prop_name: &'static str,
) -> JsResult<()> {
    let Some(o) = init else { return Ok(()) };
    let v = o.get_atom(prop_name)?;
    if v.is_undefined() {
        return Ok(());
    }
    let what = format!("Failed to construct '{event_name}': The provided value cannot be converted to a sequence.");
    let seq = s.sequence(v, &what)?;
    let len = seq.get_atom("length")?.to_number()? as u32;
    let page = page_of(s)?;
    for i in 0..len {
        let item = seq.get_index(i)?;
        let element = s
            .unwrap::<crate::node::Node>(item)
            .filter(|n| Rc::ptr_eq(&n.page().dom, &page.dom) && n.page().dom.borrow().element(n.id).is_ok());
        match element {
            Some(n) => f.changed_elements.push(n.id),
            None => {
                return Err(JsError::Type(
                    format!(
                        "Failed to construct '{event_name}': Failed to read the '{prop_name}' property from '{event_name}Init': Failed to convert value to 'Element'."
                    )
                    .into(),
                ))
            }
        }
    }
    Ok(())
}

/// `changedElements` of a CanvasPaintEventInit: a sequence of Elements.
fn fill_canvas_paint<'s>(s: &Scope<'s>, f: &mut EventFields, init: Option<Object<'s>>) -> JsResult<()> {
    fill_elements_list(s, f, init, "CanvasPaintEvent", "changedElements")
}

/// `elements` of an ElementGeometryUpdateEventInit: a sequence of Elements.
fn fill_element_geometry_update<'s>(s: &Scope<'s>, f: &mut EventFields, init: Option<Object<'s>>) -> JsResult<()> {
    fill_elements_list(s, f, init, "ElementGeometryUpdateEvent", "elements")
}

pub struct PopStateEvent;
impl JsClass for PopStateEvent {
    const NAME: &'static str = "PopStateEvent";
    type Data = EventData;
    type Parent = Event;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(1, |s, nt, a| {
            construct::<PopStateEvent>(s, nt, a, EventInterface::PopStateEvent, fill_popstate)
        });
        def.getter("state", |s, e| Ok(e.fields.borrow().state.as_ref().map_or(s.null(), |p| p.get(s))));
        def.getter("hasUAVisualTransition", |s, e| Ok(s.boolean(e.fields.borrow().has_ua_visual_transition)));
    }
}

fn nullable_string<'s>(s: &Scope<'s>, v: &Option<String>) -> pyro_js::Value<'s> {
    v.as_deref().map_or(s.null(), |v| s.string(v))
}

/// `storage` events (HTML Web Storage): the change another same-origin
/// document made to a storage area this window shares.
pub struct StorageEvent;
impl JsClass for StorageEvent {
    const NAME: &'static str = "StorageEvent";
    type Data = EventData;
    type Parent = Event;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(1, |s, nt, a| construct::<StorageEvent>(s, nt, a, EventInterface::StorageEvent, fill_storage));
        def.getter("key", |s, e| Ok(nullable_string(s, &e.fields.borrow().storage_key)));
        def.getter("oldValue", |s, e| Ok(nullable_string(s, &e.fields.borrow().storage_old)));
        def.getter("newValue", |s, e| Ok(nullable_string(s, &e.fields.borrow().storage_new)));
        def.getter("url", |s, e| Ok(s.string(&e.fields.borrow().storage_url)));
        def.method("initStorageEvent", 1, |s, e, a| {
            let ty = arg_string(&a, 0, "StorageEvent.initStorageEvent")?;
            if e.state.borrow().dispatching {
                return Ok(s.undefined());
            }
            init_event_state(e, &ty, a.get(1).to_bool(), a.get(2).to_bool());
            let nullable = |v: pyro_js::Value<'_>| -> JsResult<Option<String>> {
                if v.is_undefined() || v.is_null() {
                    Ok(None)
                } else {
                    Ok(Some(dom_string(v)?))
                }
            };
            let area = a.get(7);
            let area = if area.is_undefined() || area.is_null() {
                None
            } else if crate::storage::is_storage(s, area) {
                Some(StorageAreaRef::Object(Persistent::new(s, area)))
            } else {
                return Err(JsError::Type("parameter 8 is not of type 'Storage'.".into()));
            };
            let mut f = e.fields.borrow_mut();
            f.storage_key = nullable(a.get(3))?;
            f.storage_old = nullable(a.get(4))?;
            f.storage_new = nullable(a.get(5))?;
            f.storage_url = if a.get(6).is_undefined() { String::new() } else { dom_string(a.get(6))? };
            f.storage_area = area;
            drop(f);
            e.refresh_wrappers();
            Ok(s.undefined())
        });
        def.getter("storageArea", |s, e| {
            let session = match &e.fields.borrow().storage_area {
                None => return Ok(s.null()),
                Some(StorageAreaRef::Object(p)) => return Ok(p.get(s)),
                Some(StorageAreaRef::Window { session }) => *session,
                Some(StorageAreaRef::Handle { session, .. }) => {
                    return crate::storage::handle_storage(s, &e.page, *session);
                }
            };
            crate::storage::window_storage(s, &e.page, session)
        });
    }
}

pub struct HashChangeEvent;
impl JsClass for HashChangeEvent {
    const NAME: &'static str = "HashChangeEvent";
    type Data = EventData;
    type Parent = Event;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(1, |s, nt, a| {
            construct::<HashChangeEvent>(s, nt, a, EventInterface::HashChangeEvent, fill_hashchange)
        });
        def.getter("oldURL", |s, e| Ok(s.string(&e.fields.borrow().old_url)));
        def.getter("newURL", |s, e| Ok(s.string(&e.fields.borrow().new_url)));
    }
}

/// `change` events of a `MediaQueryList` (its query and whether it matches
/// now; the embedder fires them when an emulation change flips a query).
pub struct MediaQueryListEvent;
impl JsClass for MediaQueryListEvent {
    const NAME: &'static str = "MediaQueryListEvent";
    type Data = EventData;
    type Parent = Event;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(1, |s, nt, a| {
            construct::<MediaQueryListEvent>(s, nt, a, EventInterface::MediaQueryListEvent, fill_media_query)
        });
        def.getter("media", |s, e| Ok(s.string(&e.fields.borrow().media_query)));
        def.getter("matches", |s, e| Ok(s.boolean(e.fields.borrow().media_matches)));
    }
}

pub struct PageTransitionEvent;
impl JsClass for PageTransitionEvent {
    const NAME: &'static str = "PageTransitionEvent";
    type Data = EventData;
    type Parent = Event;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(1, |s, nt, a| {
            construct::<PageTransitionEvent>(s, nt, a, EventInterface::PageTransitionEvent, fill_pagetransition)
        });
        def.getter("persisted", |s, e| Ok(s.boolean(e.fields.borrow().persisted)));
    }
}

/// HTML `PageRevealEvent`: fired at a document's first rendering opportunity.
pub struct PageRevealEvent;
impl JsClass for PageRevealEvent {
    const NAME: &'static str = "PageRevealEvent";
    type Data = EventData;
    type Parent = Event;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(1, |s, nt, a| {
            construct::<PageRevealEvent>(s, nt, a, EventInterface::PageRevealEvent, fill_page_reveal_swap)
        });
        def.getter("viewTransition", |s, e| Ok(e.fields.borrow().view_transition.as_ref().map_or(s.null(), |p| p.get(s))));
    }
}

/// HTML `PageSwapEvent`: fired at a document about to be replaced by a cross-document navigation.
pub struct PageSwapEvent;
impl JsClass for PageSwapEvent {
    const NAME: &'static str = "PageSwapEvent";
    type Data = EventData;
    type Parent = Event;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(1, |s, nt, a| {
            construct::<PageSwapEvent>(s, nt, a, EventInterface::PageSwapEvent, fill_page_reveal_swap)
        });
        def.getter("viewTransition", |s, e| Ok(e.fields.borrow().view_transition.as_ref().map_or(s.null(), |p| p.get(s))));
        def.getter("activation", |s, e| Ok(e.fields.borrow().activation.as_ref().map_or(s.null(), |p| p.get(s))));
    }
}

/// `InstallResultEvent` (WICG install element, tentative): the outcome of an `<install>`
/// element's installation, `installresult`.
pub struct InstallResultEvent;
impl JsClass for InstallResultEvent {
    const NAME: &'static str = "InstallResultEvent";
    type Data = EventData;
    type Parent = Event;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(1, |s, nt, a| {
            construct::<InstallResultEvent>(s, nt, a, EventInterface::InstallResultEvent, fill_install_result)
        });
        def.getter("result", |s, e| {
            let result = e.fields.borrow().install_result;
            Ok(s.string(if result.is_empty() { "aborted" } else { result }))
        });
    }
}

/// CSS Animations `AnimationEvent` (`animationstart`, `animationiteration`,
/// `animationend`, `animationcancel`).
pub struct AnimationEvent;
impl JsClass for AnimationEvent {
    const NAME: &'static str = "AnimationEvent";
    type Data = EventData;
    type Parent = Event;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(1, |s, nt, a| {
            construct::<AnimationEvent>(s, nt, a, EventInterface::AnimationEvent, fill_animation)
        });
        def.getter("animationName", |s, e| Ok(s.string(&e.fields.borrow().animation_name)));
        def.getter("animation", |s, e| css_event_animation_of(s, e));
        def.getter("elapsedTime", |s, e| Ok(s.number(e.fields.borrow().elapsed_time)));
        def.getter("pseudoElement", |s, e| Ok(s.string(&e.fields.borrow().pseudo_element)));
    }
}

/// CSS Transitions `TransitionEvent` (`transitionrun`, `transitionstart`,
/// `transitionend`, `transitioncancel`).
pub struct TransitionEvent;
impl JsClass for TransitionEvent {
    const NAME: &'static str = "TransitionEvent";
    type Data = EventData;
    type Parent = Event;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(1, |s, nt, a| {
            construct::<TransitionEvent>(s, nt, a, EventInterface::TransitionEvent, fill_transition)
        });
        def.getter("propertyName", |s, e| Ok(s.string(&e.fields.borrow().property_name)));
        def.getter("animation", |s, e| css_event_animation_of(s, e));
        def.getter("elapsedTime", |s, e| Ok(s.number(e.fields.borrow().elapsed_time)));
        def.getter("pseudoElement", |s, e| Ok(s.string(&e.fields.borrow().pseudo_element)));
    }
}

/// Extract the internal origin from either a MessageEvent or the service
/// worker's ExtendableMessageEvent, whose native base is Event. Neither a
/// prototype nor a public origin property can install this field.
pub(crate) fn message_origin(s: &Scope<'_>, value: Value<'_>) -> Option<crate::origin::OriginValue> {
    s.unwrap::<Event>(value)?.fields.borrow().message_origin.as_deref().cloned()
}

pub(crate) fn serialize_message_origin(key: &str) -> &str {
    if key.starts_with("opaque:") || key.starts_with("opaque-document:") { "null" } else { key }
}

impl EventFields {
    pub(crate) fn set_sender_origin(&mut self, key: String) {
        self.origin = serialize_message_origin(&key).to_owned();
        self.message_origin = crate::origin::OriginValue::from_key(key).map(Box::new);
    }
}

pub struct MessageEvent;
impl JsClass for MessageEvent {
    const NAME: &'static str = "MessageEvent";
    type Data = EventData;
    type Parent = Event;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(1, |s, nt, a| construct::<MessageEvent>(s, nt, a, EventInterface::MessageEvent, fill_message));
        def.getter("data", |s, e| Ok(e.fields.borrow().message_data.as_ref().map_or(s.null(), |p| p.get(s))));
        def.getter("origin", |s, e| Ok(s.string(&e.fields.borrow().origin)));
        def.getter("lastEventId", |s, e| Ok(s.string(e.fields.borrow().last_event_id.as_deref().unwrap_or(""))));
        def.getter("source", |s, e| {
            let window = e.fields.borrow().message_source_window.clone();
            if let Some(window) = window {
                return window(s);
            }
            let source = e.fields.borrow().message_source;
            crate::target::target_value(s, &e.page, source)
        });
        def.getter("userActivation", |s, e| {
            Ok(e.fields.borrow().message_user_activation.as_ref().map_or(s.null(), |p| s.rehome(p.get(s))))
        });
        // [SameObject], a FrozenArray<MessagePort>: `evt.ports.push(...)` throws a TypeError, and the
        // empty list of an event without ports is one array too.
        def.getter("ports", |s, e| {
            let current = e.fields.borrow().message_ports.as_ref().map(|p| s.rehome(p.get(s)));
            let ports = match current {
                Some(ports) => ports,
                None => {
                    let ports = s.array(&[])?.value();
                    let held = Persistent::new(s, ports);
                    e.fields.borrow_mut().message_ports = Some(held);
                    ports
                }
            };
            if let Some(list) = ports.as_object() {
                let freeze = s.global().get_atom("Object")?.as_object().expect("Object").get_atom("freeze")?;
                freeze.as_object().expect("Object.freeze").call(None, &[list.value()])?;
            }
            Ok(ports)
        });
        // `initMessageEvent(type, bubbles, cancelable, data, origin, lastEventId, source, ports)`
        // (legacy): like the constructor's dictionary, ignored while the event is dispatched.
        def.method("initMessageEvent", 1, |s, e, a| {
            let ty = arg_string(&a, 0, "MessageEvent.initMessageEvent")?;
            if e.state.borrow().dispatching {
                return Ok(s.undefined());
            }
            let init = s.object();
            init.set_atom("data", if a.len() > 3 { a.get(3) } else { s.null() })?;
            init.set_atom("origin", a.get(4))?;
            init.set_atom("lastEventId", a.get(5))?;
            init.set_atom("source", a.get(6))?;
            let ports = a.get(7);
            init.set_atom("ports", if ports.is_undefined() { s.array(&[])?.value() } else { ports })?;
            // Filled apart, then moved in: reading the ports runs no code holding this event.
            let mut filled = EventFields::default();
            fill_message(s, &mut filled, Some(init))?;
            init_event_state(e, &ty, a.get(1).to_bool(), a.get(2).to_bool());
            {
                let mut f = e.fields.borrow_mut();
                f.message_data = filled.message_data.take();
                f.message_ports = filled.message_ports.take();
                f.origin = std::mem::take(&mut filled.origin);
                f.last_event_id = filled.last_event_id.take();
                f.message_source_window = filled.message_source_window.take();
                f.message_source = None;
            }
            e.refresh_wrappers();
            Ok(s.undefined())
        });
    }
}

/// Registers all event classes on the engine.
/// The events a worker's realm exposes.
pub(crate) fn register_for_worker(engine: &pyro_js::Engine) {
    engine.register::<Event>();
    engine.register::<InputDeviceCapabilities>();
    engine.register::<CustomEvent>();
    engine.register::<ProgressEvent>();
    engine.register::<ErrorEvent>();
    engine.register::<PromiseRejectionEvent>();
    engine.register::<MessageEvent>();
}

pub(crate) fn register(engine: &pyro_js::Engine) {
    engine.register::<Event>();
    engine.register::<InputDeviceCapabilities>();
    engine.register::<CustomEvent>();
    engine.register::<UiEvent>();
    engine.register::<FocusEvent>();
    engine.register::<MouseEvent>();
    engine.register::<PointerEvent>();
    engine.register::<WheelEvent>();
    engine.register::<DragEvent>();
    engine.register::<KeyboardEvent>();
    engine.register::<InputEvent>();
    engine.register::<CompositionEvent>();
    engine.register::<GamepadEvent>();
    engine.register::<TextEvent>();
    engine.register::<TimeEvent>();
    engine.register::<BeforeUnloadEvent>();
    engine.register::<DeviceMotionEvent>();
    engine.register::<DeviceMotionEventAcceleration>();
    engine.register::<DeviceMotionEventRotationRate>();
    engine.register::<DeviceOrientationEvent>();
    engine.register::<ProgressEvent>();
    engine.register::<ErrorEvent>();
    engine.register::<PromiseRejectionEvent>();
    engine.register::<SubmitEvent>();
    engine.register::<FormDataEvent>();
    engine.register::<PopStateEvent>();
    engine.register::<HashChangeEvent>();
    engine.register::<PageTransitionEvent>();
    engine.register::<PageRevealEvent>();
    engine.register::<PageSwapEvent>();
    engine.register::<InstallResultEvent>();
    engine.register::<MessageEvent>();
    engine.register::<StorageEvent>();
    engine.register::<MediaQueryListEvent>();
    engine.register::<Touch>();
    engine.register::<TouchList>();
    engine.register::<TouchEvent>();
    engine.register::<AnimationEvent>();
    engine.register::<TransitionEvent>();
    engine.register::<ToggleEvent>();
    engine.register::<CanvasPaintEvent>();
    engine.register::<ElementGeometryUpdateEvent>();
    engine.register::<SnapEvent>();
    engine.register::<ContentVisibilityAutoStateChangeEvent>();
    engine.register::<CommandEvent>();
    engine.register::<InterestEvent>();
}

/// A `Touch` wrapper's state.
pub struct TouchData {
    page: Rc<PageDom>,
    point: TouchPoint,
}

pub struct Touch;
impl JsClass for Touch {
    const NAME: &'static str = "Touch";
    type Data = Rc<TouchData>;
    type Parent = pyro_js::NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(1, |s, nt, a| {
            let page = page_of(s)?;
            let init = a
                .get(0)
                .as_object()
                .ok_or_else(|| JsError::Type("Failed to construct 'Touch': 1 argument required, but only 0 present.".into()))?;
            let identifier = init.get_atom("identifier")?;
            if identifier.is_undefined() {
                return Err(JsError::Type(
                    "Failed to construct 'Touch': Failed to read the 'identifier' property from 'TouchInit': Required member is undefined.".into(),
                ));
            }
            let target = init.get_atom("target")?;
            if target.is_undefined() {
                return Err(JsError::Type(
                    "Failed to construct 'Touch': Failed to read the 'target' property from 'TouchInit': Required member is undefined.".into(),
                ));
            }
            let target = event_target_key(s, target).ok_or_else(|| {
                JsError::Type("Failed to construct 'Touch': Failed to read the 'target' property from 'TouchInit': Failed to convert value to 'EventTarget'.".into())
            })?;
            let num = |name: &'static str, default: f64| get_num(Some(init), name, default);
            let point = TouchPoint {
                identifier: identifier.to_number()? as i64,
                target: Some(target),
                client_x: num("clientX", 0.0)?,
                client_y: num("clientY", 0.0)?,
                screen_x: num("screenX", 0.0)?,
                screen_y: num("screenY", 0.0)?,
                page_x: num("pageX", 0.0)?,
                page_y: num("pageY", 0.0)?,
                radius_x: num("radiusX", 0.0)?,
                radius_y: num("radiusY", 0.0)?,
                rotation_angle: num("rotationAngle", 0.0)?,
                force: num("force", 0.0)?,
            };
            s.wrap_new::<Touch>(Rc::new(TouchData { page, point }), nt, None)
        });
        def.getter("identifier", |s, t| Ok(s.number(t.point.identifier as f64)));
        def.getter("target", |s, t| target_value(s, &t.page, t.point.target));
        def.getter("clientX", |s, t| Ok(s.number(t.point.client_x)));
        def.getter("clientY", |s, t| Ok(s.number(t.point.client_y)));
        def.getter("screenX", |s, t| Ok(s.number(t.point.screen_x)));
        def.getter("screenY", |s, t| Ok(s.number(t.point.screen_y)));
        def.getter("pageX", |s, t| Ok(s.number(t.point.page_x)));
        def.getter("pageY", |s, t| Ok(s.number(t.point.page_y)));
        def.getter("radiusX", |s, t| Ok(s.number(t.point.radius_x)));
        def.getter("radiusY", |s, t| Ok(s.number(t.point.radius_y)));
        def.getter("rotationAngle", |s, t| Ok(s.number(t.point.rotation_angle)));
        def.getter("force", |s, t| Ok(s.number(t.point.force)));
        def.getter("altitudeAngle", |s, _t| Ok(s.number(f64::from(std::f32::consts::FRAC_PI_2))));
        def.getter("azimuthAngle", |s, _t| Ok(s.number(0.0)));
        def.getter("touchType", |s, _t| Ok(s.string("direct")));
    }
}

fn event_target_key(s: &Scope<'_>, v: pyro_js::Value<'_>) -> Option<TargetKey> {
    if let Some(n) = s.unwrap::<crate::node::Node>(v) {
        return Some(n.target.key);
    }
    s.unwrap::<crate::target::EventTarget>(v).map(|t| t.key)
}

/// A `TouchList`'s state: the touches, wrapped on access (or preserved from `TouchEventInit`).
pub struct TouchListData {
    page: Rc<PageDom>,
    points: Vec<TouchPoint>,
    objects: Vec<Option<Persistent>>,
}

impl TouchListData {
    fn touch<'s>(&self, s: &Scope<'s>, i: usize) -> JsResult<Option<pyro_js::Value<'s>>> {
        if let Some(Some(obj)) = self.objects.get(i) {
            return Ok(Some(obj.get(s)));
        }
        let Some(point) = self.points.get(i) else { return Ok(None) };
        Ok(Some(s.wrap::<Touch>(Rc::new(TouchData { page: self.page.clone(), point: point.clone() }), None)?.value()))
    }
}

pub struct TouchList;
impl JsClass for TouchList {
    const NAME: &'static str = "TouchList";
    type Data = Rc<TouchListData>;
    type Parent = pyro_js::NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.getter("length", |s, l| Ok(s.number(l.points.len() as f64)));
        def.method("item", 1, |s, l, a| {
            a.require(1, "TouchList.item")?;
            let i = a.get(0).to_number()?;
            let i = if i.is_finite() { i.trunc().rem_euclid(4294967296.0) as usize } else { 0 };
            Ok(l.touch(s, i)?.unwrap_or_else(|| s.null()))
        });
        def.legacy_platform_object();
        def.indexed(|s, l, i| l.touch(s, i as usize));
        def.indexed_iterator();
    }
}

/// A `TouchList` over `points` and optional preserved `Touch` objects.
fn touch_list<'s>(
    s: &Scope<'s>,
    page: &Rc<PageDom>,
    points: Vec<TouchPoint>,
    objects: Vec<Option<Persistent>>,
) -> JsResult<pyro_js::Value<'s>> {
    Ok(s.wrap::<TouchList>(Rc::new(TouchListData { page: page.clone(), points, objects }), None)?.value())
}

fn touch_points<'s>(s: &Scope<'s>, init: Option<Object<'s>>, name: &'static str) -> JsResult<(Vec<TouchPoint>, Vec<Persistent>)> {
    let Some(list) = init.map(|o| o.get_atom(name)).transpose()?.and_then(|v| v.as_object()) else {
        return Ok((Vec::new(), Vec::new()));
    };
    let mut out = Vec::new();
    let mut objs = Vec::new();
    for i in 0..list.get_atom("length")?.to_number()? as u32 {
        let v = list.get_index(i)?;
        let touch = s.unwrap::<Touch>(v).ok_or_else(|| {
            JsError::Type(format!("Failed to construct 'TouchEvent': Failed to read the '{name}' property from 'TouchEventInit': Failed to convert value to 'Touch'.").into())
        })?;
        out.push(touch.point.clone());
        objs.push(Persistent::new(s, v));
    }
    Ok((out, objs))
}

fn fill_touch<'s>(s: &Scope<'s>, f: &mut EventFields, init: Option<Object<'s>>) -> JsResult<()> {
    fill_ui(s, f, init)?;
    fill_modifiers(f, init)?;
    let (touches, touches_objs) = touch_points(s, init, "touches")?;
    let (target_touches, target_objs) = touch_points(s, init, "targetTouches")?;
    let (changed_touches, changed_objs) = touch_points(s, init, "changedTouches")?;
    f.touch = Some(Rc::new(TouchLists { touches, target_touches, changed_touches }));
    f.touch_objects = Some([touches_objs, target_objs, changed_objs]);
    Ok(())
}

fn retarget_touches(
    e: &EventData,
    points: &[TouchPoint],
    objs: Option<&[Persistent]>,
) -> (Vec<TouchPoint>, Vec<Option<Persistent>>) {
    let cur = e.state.borrow().current_target;
    let Some(cur) = cur else {
        let kept = match objs {
            Some(list) => list.iter().map(|p| Some(p.clone())).collect(),
            None => Vec::new(),
        };
        return (points.to_vec(), kept);
    };
    let dom = e.page.dom.borrow();
    let viewer = match cur {
        TargetKey::Node(_) => cur,
        _ => dom.node_key(e.page.document()).unwrap_or(cur),
    };
    let mut out_points = Vec::with_capacity(points.len());
    let mut out_objs = Vec::with_capacity(points.len());
    for (i, p) in points.iter().enumerate() {
        let mut p = p.clone();
        let mut retargeted = false;
        if let Some(t) = p.target {
            let rt = dom.retarget_live(t, viewer);
            if rt != t {
                p.target = Some(rt);
                retargeted = true;
            }
        }
        out_points.push(p);
        out_objs.push(if retargeted { None } else { objs.and_then(|list| list.get(i).cloned()) });
    }
    (out_points, out_objs)
}

pub struct TouchEvent;
impl JsClass for TouchEvent {
    const NAME: &'static str = "TouchEvent";
    type Data = EventData;
    type Parent = UiEvent;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(1, |s, nt, a| construct::<TouchEvent>(s, nt, a, EventInterface::TouchEvent, fill_touch));
        def.getter("touches", |s, e| {
            let fields = e.fields.borrow();
            let lists = fields.touch.clone().unwrap_or_default();
            let (points, objs) = retarget_touches(e, &lists.touches, fields.touch_objects.as_ref().map(|a| a[0].as_slice()));
            drop(fields);
            touch_list(s, &e.page, points, objs)
        });
        def.getter("targetTouches", |s, e| {
            let fields = e.fields.borrow();
            let lists = fields.touch.clone().unwrap_or_default();
            let (points, objs) = retarget_touches(e, &lists.target_touches, fields.touch_objects.as_ref().map(|a| a[1].as_slice()));
            drop(fields);
            touch_list(s, &e.page, points, objs)
        });
        def.getter("changedTouches", |s, e| {
            let fields = e.fields.borrow();
            let lists = fields.touch.clone().unwrap_or_default();
            let (points, objs) = retarget_touches(e, &lists.changed_touches, fields.touch_objects.as_ref().map(|a| a[2].as_slice()));
            drop(fields);
            touch_list(s, &e.page, points, objs)
        });
        def.getter("ctrlKey", |s, e| Ok(s.boolean(e.fields.borrow().ctrl_key)));
        def.getter("shiftKey", |s, e| Ok(s.boolean(e.fields.borrow().shift_key)));
        def.getter("altKey", |s, e| Ok(s.boolean(e.fields.borrow().alt_key)));
        def.getter("metaKey", |s, e| Ok(s.boolean(e.fields.borrow().meta_key)));
        def.pure_method("getModifierState", 1, |s, e, a| {
            let k = arg_string(&a, 0, "getModifierState")?;
            Ok(s.boolean(modifier_state(&e.fields.borrow(), &k)))
        });
    }
}
