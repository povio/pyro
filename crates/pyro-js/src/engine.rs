//! The per-thread JavaScriptCore engine (one `JSContextGroup` = one VM/heap).

use crate::class::{self, ClassRegistry};
use crate::error::{JsError, JsException};
use crate::realm::{Realm, RealmId, RealmInner, RealmOptions, Scope};
use crate::value::{Object, Value};
use pyro_jsc_sys as sys;
use std::cell::{Cell, RefCell};
use std::os::raw::c_void;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
pub use sys::modules::ModulePrecompileStats;
pub use sys::spi::JSBytecodeCacheStats as BytecodeCacheStats;

/// Optional engine features, detected at runtime. Missing private SPI never
/// crashes: the dependent operation reports `JsError::Unsupported`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capabilities {
    /// `JSWeak*`: wrapper identity maps (required for DOM bindings).
    pub weak_refs: bool,
    /// `JSScript` module SPI: ES modules and dynamic `import()`.
    pub modules: bool,
    /// Import maps, bare specifiers and `import.meta.resolve` (patched JavaScriptCore).
    pub import_maps: bool,
    /// JSON and CSS module scripts (`with { type: "json" }`): the fetcher sees
    /// each request's [`crate::ModuleType`] (patched JavaScriptCore).
    pub typed_modules: bool,
    /// `JSGlobalContextSetUnhandledRejectionCallback`.
    pub unhandled_rejections: bool,
    /// `JSContextGroupSetExecutionTimeLimit`: termination of running scripts.
    pub termination: bool,
    /// `JSObject{Get,Set}PrivateProperty`: GC-traced hidden slots on wrappers.
    pub hidden_properties: bool,
    /// No-trap inspection of native proxy targets, including global proxies.
    pub proxy_targets: bool,
    /// Native global-object detection, including globals retained after realm disposal.
    pub object_global_context: bool,
    /// fork() support (patched JavaScriptCore): [`Engine::prepare_for_fork`].
    pub fork: bool,
    /// Constant attributes of a realm's global (patched JavaScriptCore):
    /// [`crate::Scope::define_global_constant`] and
    /// [`crate::Scope::define_lazy_global_constant`].
    pub global_constants: bool,
}

impl Capabilities {
    pub fn detect() -> Capabilities {
        let spi = sys::spi::get();
        Capabilities {
            weak_refs: spi.weak().is_some(),
            // SAFETY: plain capability probe without arguments.
            modules: unsafe { sys::modules::pyro_jsc_modules_available() } == 1,
            // SAFETY: plain capability probe without arguments.
            import_maps: unsafe { sys::modules::pyro_jsc_import_maps_available() } == 1,
            // SAFETY: plain capability probe without arguments.
            typed_modules: unsafe { sys::modules::pyro_jsc_typed_modules_available() } == 1,
            unhandled_rejections: spi.set_unhandled_rejection_callback.is_some(),
            termination: spi.set_execution_time_limit.is_some() && spi.clear_execution_time_limit.is_some(),
            hidden_properties: spi.get_private_property.is_some() && spi.set_private_property.is_some(),
            proxy_targets: spi.get_proxy_target.is_some(),
            object_global_context: spi.get_object_global_context.is_some(),
            fork: spi.fork().is_some(),
            global_constants: spi.set_constant_accessor.is_some()
                && spi.set_lazy_constant_accessor.is_some()
                && spi.set_constant_accessor_initializer.is_some()
                && spi.clear_constant_accessors.is_some()
                && spi.get_proxy_target.is_some(),
        }
    }
}

/// Console message severity (maps to CDP `Runtime.consoleAPICalled.type`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsoleLevel {
    Log,
    Debug,
    Info,
    Warning,
    Error,
    Dir,
    Dirxml,
    Table,
    Trace,
    Assert,
    Clear,
    Count,
    TimeEnd,
    StartGroup,
    StartGroupCollapsed,
    EndGroup,
}

impl ConsoleLevel {
    /// The CDP `type` string.
    pub fn cdp_type(self) -> &'static str {
        match self {
            ConsoleLevel::Log => "log",
            ConsoleLevel::Debug => "debug",
            ConsoleLevel::Info => "info",
            ConsoleLevel::Warning => "warning",
            ConsoleLevel::Error => "error",
            ConsoleLevel::Dir => "dir",
            ConsoleLevel::Dirxml => "dirxml",
            ConsoleLevel::Table => "table",
            ConsoleLevel::Trace => "trace",
            ConsoleLevel::Assert => "assert",
            ConsoleLevel::Clear => "clear",
            ConsoleLevel::Count => "count",
            ConsoleLevel::TimeEnd => "timeEnd",
            ConsoleLevel::StartGroup => "startGroup",
            ConsoleLevel::StartGroupCollapsed => "startGroupCollapsed",
            ConsoleLevel::EndGroup => "endGroup",
        }
    }
}

/// Observer for engine events; installed by the embedder (CLI or CDP session).
/// Called synchronously on the engine thread, possibly while JS is on the
/// stack: implementations must not re-enter the event loop.
pub trait EngineHooks {
    fn console_api(&self, _realm: &Realm, _level: ConsoleLevel, _args: &[Value<'_>]) {}
    fn exception_thrown(&self, _realm: &Realm, _exception: &JsException) {}
    fn unhandled_rejection(&self, _realm: &Realm, _exception: &JsException) {}
    fn realm_created(&self, _realm: &Realm) {}
    fn realm_destroyed(&self, _id: RealmId) {}
    /// Page JavaScript called a binding [`Scope::install_binding`] defined
    /// (CDP `Runtime.bindingCalled`).
    fn binding_called(&self, _realm: &Realm, _name: &str, _payload: &str) {}
}

pub(crate) struct EngineInner {
    group: sys::JSContextGroupRef,
    /// Context kept alive for the engine's lifetime and used for engine-level
    /// operations (protect/unprotect) that must not depend on a page realm.
    root: sys::JSGlobalContextRef,
    /// Protected empty JS string `""` shared across all realms of this VM
    /// (created eagerly before any `heap_counts` baseline is taken).
    empty_string: sys::JSValueRef,
    pub(crate) caps: Capabilities,
    pub(crate) classes: RefCell<ClassRegistry>,
    /// The live realms by their global context (the address of the context,
    /// which a callback receives): a callback that cannot tell its realm from
    /// its function or receiver finds it here with one hash lookup. A realm
    /// enters at creation and leaves when it is disposed.
    pub(crate) realms: RefCell<rustc_hash::FxHashMap<usize, Weak<RealmInner>>>,
    pub(crate) hooks: RefCell<Option<Rc<dyn EngineHooks>>>,
    pub(crate) next_realm_id: Cell<u32>,
    terminate: Arc<TerminateState>,
    /// Whether JSC's execution time limit is currently armed (lazily enabled
    /// when a `TerminateHandle` or interrupt check is created so top-level VM
    /// entries do not pay a CPU-time syscall per call when nothing can fire).
    watchdog_armed: Cell<bool>,
    /// Whether an interrupt check is currently installed on this engine.
    interrupt_check_active: Cell<bool>,
    /// Whether at least one `TerminateHandle` has been handed out.
    terminate_handle_issued: Cell<bool>,
    /// Payload headers queued by GC finalizers, which may run on any thread.
    pub(crate) finalized: Arc<class::FinalizeQueue>,
    /// Payloads of the owned wrappers that were alive when `shutdown` took
    /// them from the collector, until the VM is released.
    pub(crate) orphaned: RefCell<Vec<usize>>,
    /// Where JavaScriptCore counts the dead owned wrappers whose payloads it
    /// holds for `class::drain_tracked` (null without that SPI, and once the
    /// VM is released): asked after every native callback, so one load.
    dead_tracked: Cell<*const std::sync::atomic::AtomicUsize>,
    /// Set once the VM has been torn down; `Persistent`s then skip unprotect.
    shut_down: Cell<bool>,
    /// The owning `Engine` handle was dropped: callbacks no longer resolve to
    /// this engine and a new engine may be created on the thread.
    owner_dropped: Cell<bool>,
    /// When [`Engine::release_closed`] actually collects.
    release_gate: ReleaseGate,
    /// The process footprint when this VM was made, last settled or forked:
    /// what [`Engine::settle_if_grown`] measures growth from (`u64::MAX`
    /// where the footprint cannot be read, so it never collects there).
    idle_floor: Cell<u64>,
    /// Payloads of the member functions made with the patched JSC's
    /// `JSObjectMakeFunctionWithCallbackAndData`, which have no finalizer, and
    /// for no live realm: they live as long as the engine, which outlives
    /// every realm. A live realm owns its functions' payloads
    /// (`RealmInner::member_fns`) and retires them when it is disposed.
    pub(crate) member_payloads: RefCell<Vec<Box<class::MemberPayload>>>,
    /// Disposed realms' member payloads, each realm's with a weak handle to
    /// its global object: freed once the collector finds that global dead
    /// ([`EngineInner::release_dead_members`]). Every function points at its
    /// realm's global (its structure does), so none of them is alive then.
    retired_members: RefCell<Vec<RetiredMembers>>,
    /// Realms that linger (`Realm::linger`) until their global object dies.
    pub(crate) lingering: RefCell<Vec<Rc<RealmInner>>>,
    /// The embedder's wake for the VM's deferred work ([`Engine::set_deferred_work_waker`]),
    /// boxed twice so the engine hands JavaScriptCore one stable thin pointer.
    deferred_waker: RefCell<Option<Box<DeferredWaker>>>,
    /// Cross-origin WindowProxy delegate callback (patch 0057).
    cross_origin_proxy_delegate: RefCell<Option<Box<CrossOriginProxyDelegate>>>,
    /// Fast flags avoiding JS helper entries / `object_realm` FFI calls when no
    /// popup or cross-origin WindowProxy has ever been created in this engine.
    pub(crate) has_popup_proxies: Cell<bool>,
    pub(crate) has_cross_origin_windows: Cell<bool>,
    has_cross_origin_delegate: Cell<bool>,
    /// Garbage collections seen, for sweeping the realms' interned strings.
    pub(crate) collections: crate::interned::Collections,
    /// The property hooks' switches (see [`class::HookState`]).
    pub(crate) hook_state: class::HookState,
    /// COOP access reporting: whether some document names a reporting endpoint, and the one-element
    /// array holding it that the WindowProxy helpers of every realm read (null until first needed).
    coop_on: Cell<bool>,
    coop_flag: Cell<sys::JSObjectRef>,
    /// The values [`crate::HeldValue`]s keep alive.
    pub(crate) held: RefCell<crate::persistent::HeldValues>,
    /// Block coverage: enables not yet matched by a disable, and while on,
    /// every realm by its global context address, dead ones too, so that
    /// a source can be traced to its realm after a navigation.
    coverage_users: Cell<u32>,
    coverage_cursor: Cell<usize>,
    pub(crate) coverage_realms: RefCell<Option<rustc_hash::FxHashMap<usize, RealmId>>>,
    /// [`Engine::set_time_zone`] has overridden the host's zone.
    time_zone_set: Cell<bool>,
    /// The bytecode cache this engine's scripts and modules go through.
    bytecode_cache: RefCell<Option<Arc<crate::BytecodeCache>>>,
    /// The cached modules [`Engine::precompile_module`] took from the cache:
    /// the engine keeps their records and code, so a load of one needs
    /// neither from its entry.
    pub(crate) precompiled_from_cache: RefCell<rustc_hash::FxHashSet<crate::bytecode_cache::Key>>,
    /// [`crate::Scope::agent_value`]'s values by key, made in the root
    /// context and kept for the engine's lifetime.
    pub(crate) agent_values: RefCell<rustc_hash::FxHashMap<&'static str, crate::Persistent>>,
    /// The addresses (context, global object, its proxy target) of the realms made since this engine was
    /// made or last recycled, for [`Engine::last_proof_stack_words`]: a word of the thread's stack equal to
    /// one names a realm that is gone, and keeps its global object alive while the collector scans it.
    /// Bounded: a diagnostic, never consulted for a decision.
    realm_addresses: RefCell<rustc_hash::FxHashSet<usize>>,
    /// What the last proof's stack scan found (see [`Engine::last_proof_stack_words`]).
    proof_stack_words: Cell<usize>,
    /// A line naming where those words are, kept for the embedder when the proof refused
    /// ([`Engine::take_refusal_detail`]).
    refusal_detail: RefCell<Option<String>>,
}

/// The most realm addresses [`EngineInner::realm_addresses`] keeps.
const MAX_REALM_ADDRESSES: usize = 1 << 16;

impl EngineInner {
    pub(crate) fn note_realm_addresses(&self, addresses: [usize; 3]) {
        let mut known = self.realm_addresses.borrow_mut();
        if known.len() + 3 <= MAX_REALM_ADDRESSES {
            known.extend(addresses.into_iter().filter(|a| *a != 0));
        }
    }
}

/// A script compiled while coverage was on ([`Engine::new_scripts`],
/// [`Engine::take_coverage`]).
#[derive(Debug, Clone)]
pub struct ScriptCoverage {
    /// Unique in the process.
    pub source_id: isize,
    /// The realm the script first ran in, when it was created while coverage
    /// was on (or was live when it was turned on).
    pub realm: Option<RealmId>,
    /// The script's URL (a `//# sourceURL=` comment wins); empty for an
    /// anonymous one.
    pub url: String,
    /// For eval and `new Function`: the URL of the code that made it.
    pub origin_url: String,
    pub is_module: bool,
    /// Its text ([`Engine::new_scripts`] only).
    pub source: String,
    /// (start, end inclusive, execution count) of each basic block, in UTF-16
    /// offsets of the text ([`Engine::take_coverage`] only).
    pub blocks: Vec<(i32, i32, u64)>,
    /// [`Engine::take_coverage`] only.
    pub functions: Vec<FunctionCoverage>,
}

/// A function declared by code compiled while coverage was on.
#[derive(Debug, Clone)]
pub struct FunctionCoverage {
    pub start: u32,
    /// Its closing brace (inclusive).
    pub end: u32,
    pub executed: bool,
    pub name: String,
}

/// Decides when a closed page's garbage is worth a full collection: once the
/// process's footprint is past `RELEASE_GROWTH_MIN` or `RELEASE_GROWTH_PERCENT`
/// above its lowest reading. The footprint covers the engine's heap and the
/// native memory of closed pages alike, and costs one system call.
///
/// The reference is never raised, not even by a collection: JavaScriptCore
/// returns freed pages some time later, so a reading right after one is close
/// to the peak, and measuring from it let an app's process grow from 272 MB to
/// 726 MB over 25 navigations. A process that holds more than the threshold
/// alive collects on every close, which is what it would do without the gate.
///
/// Serving connections on several engines in one process, each sees the
/// others' growth too: that collects more often, never less.
struct ReleaseGate {
    low: Cell<u64>,
    /// The process exits once its connection is done: closes release
    /// nothing ([`Engine::skip_release_until_exit`]).
    exiting: Cell<bool>,
    /// A closed page has not been collected yet.
    pending: Cell<bool>,
    /// A closed page's compiled code has not been dropped yet
    /// ([`Engine::settle_idle`]).
    code_pending: Cell<bool>,
    /// (minimum growth in bytes, percent of the footprint).
    growth: Cell<(u64, u64)>,
    /// The growth past which a close collects at once instead of leaving
    /// the collection to an idle moment ([`Engine::release_closed`]):
    /// [`RELEASE_CEILING_FACTOR`] times `growth`.
    ceiling: Cell<(u64, u64)>,
    /// Closes past the gate whose collection was left to an idle moment
    /// that has not come yet ([`Engine::settle`] resets it).
    put_off: Cell<u32>,
    /// How many such closes in a row may wait before one collects at once
    /// ([`RELEASE_PUT_OFF_CLOSES`]).
    put_off_limit: u32,
}

/// A loop of small pages levels off about 20 MB above its first reading under
/// JavaScriptCore's own collections. A lower threshold sits under that level
/// and collects on nearly every close: at 16 MB `page.navigate.simple` took
/// 4.5 ms of CPU per navigation, at 32 MB 2.6 ms, and collecting always 4.9 ms.
const RELEASE_GROWTH_MIN: u64 = 32 << 20;
const RELEASE_GROWTH_PERCENT: u64 = 25;
/// A close past the gate leaves its collection to the idle loop; past this
/// many times the gate (128 MB or 100% of the low reading by default) it
/// collects at once: a process that never idles (back-to-back navigations
/// of an app) is still held, and at `PYRO_RELEASE_GROWTH=0`
/// every close collects, as before.
const RELEASE_CEILING_FACTOR: u64 = 4;
/// A close past the gate collects at once when this many closes before it
/// left theirs to an idle moment that never came: a process that never idles
/// holds one closed page's garbage past the gate, not up to the ceiling.
/// Measured over 60 s of back-to-back newContext/newPage/goto/close of a
/// small page: the footprint levelled off at 73-75 MB when only the ceiling
/// collected, 46-49 MB collecting at every close past the gate (as before
/// the idle release), 48-49 MB with one close left waiting, at 10.6 ms of
/// CPU per page against 10.2 and 12.4.
/// `PYRO_RELEASE_PUT_OFF=<closes>` overrides it (benchmark
/// comparison).
const RELEASE_PUT_OFF_CLOSES: u32 = 1;
const NAVIGATION_PUT_OFF_LIMIT: u32 = 7;

impl ReleaseGate {
    fn new(growth: (u64, u64)) -> ReleaseGate {
        let gate = ReleaseGate {
            low: Cell::new(u64::MAX),
            exiting: Cell::new(false),
            pending: Cell::new(false),
            code_pending: Cell::new(false),
            growth: Cell::new(growth),
            ceiling: Cell::new((0, 0)),
            put_off: Cell::new(0),
            put_off_limit: std::env::var("PYRO_RELEASE_PUT_OFF")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(RELEASE_PUT_OFF_CLOSES),
        };
        gate.set_growth(growth);
        gate
    }

    /// Sets the thresholds, the ceiling along with them.
    fn set_growth(&self, growth: (u64, u64)) {
        self.growth.set(growth);
        let (min, percent) = growth;
        self.ceiling.set((min.saturating_mul(RELEASE_CEILING_FACTOR), percent.saturating_mul(RELEASE_CEILING_FACTOR)));
    }

    /// `PYRO_RELEASE_GROWTH=<MB>[:<percent>]` overrides the
    /// thresholds (benchmark comparison); `0` collects on every close.
    fn growth_from_env() -> (u64, u64) {
        let default = (RELEASE_GROWTH_MIN, RELEASE_GROWTH_PERCENT);
        let Ok(value) = std::env::var("PYRO_RELEASE_GROWTH") else { return default };
        let (mb, percent) = value.split_once(':').unwrap_or((&value, "0"));
        match (mb.parse::<u64>(), percent.parse::<u64>()) {
            (Ok(mb), Ok(percent)) => (mb << 20, percent),
            _ => default,
        }
    }

    /// Whether a page that was just closed should be collected now.
    fn should_collect(&self, footprint: Option<u64>) -> bool {
        let Some(now) = footprint else { return true };
        let due = self.due(now);
        self.pending.set(!due);
        due
    }

    /// Whether the process has grown past the ceiling: a collection that
    /// is due runs at once instead of waiting for an idle moment. Without a
    /// footprint always, as [`ReleaseGate::should_collect`].
    fn past_ceiling(&self, footprint: Option<u64>) -> bool {
        let Some(now) = footprint else { return true };
        let low = self.observe(now);
        let (min, percent) = self.ceiling.get();
        now - low >= min.max(low / 100 * percent)
    }

    /// Whether a close past the gate collects at once: past the ceiling, or
    /// after as many closes left theirs waiting with no idle moment since.
    /// Otherwise it counts as one more.
    fn collect_due_now_with(&self, footprint: Option<u64>, limit: u32) -> bool {
        if self.past_ceiling(footprint) || self.put_off.get() >= limit {
            return true;
        }
        self.put_off.set(self.put_off.get() + 1);
        false
    }

    #[cfg(test)]
    fn collect_due_now(&self, footprint: Option<u64>) -> bool {
        self.collect_due_now_with(footprint, self.put_off_limit)
    }

    /// Leaves a collection pending only when one is due (without a
    /// footprint always, as [`ReleaseGate::should_collect`] then collects).
    fn defer_if_due(&self, footprint: Option<u64>) {
        if footprint.is_none_or(|now| self.due(now)) {
            self.pending.set(true);
            self.code_pending.set(true);
        }
    }

    /// Whether the process has grown past the threshold since its lowest
    /// reading, `now` included.
    fn due(&self, now: u64) -> bool {
        let low = self.observe(now);
        let (min, percent) = self.growth.get();
        now - low >= min.max(low / 100 * percent)
    }

    /// Records a reading without deciding anything; the lowest so far.
    fn observe(&self, now: u64) -> u64 {
        let low = self.low.get().min(now);
        self.low.set(low);
        low
    }

    /// The process's pages are another's now: the next reading is the first.
    fn forked(&self) {
        self.low.set(u64::MAX);
        self.pending.set(false);
        self.code_pending.set(false);
        self.put_off.set(0);
    }
}

/// The growth of the process footprint past which a quiet VM is collected
/// ([`Engine::settle_if_grown`]): bytes, and percent of the footprint it grew
/// from, whichever is larger. A full collection costs the live heap, so a
/// large process waits for proportionally more.
const IDLE_GROWTH: (u64, u64) = (16 << 20, 12);

/// Whether this process is a fork made with an engine alive
/// ([`Engine::did_fork`]): a forked connection's, which exits when the
/// connection ends. Its threads' engines, a worker's included, do not collect
/// when quiet ([`Engine::settle_if_grown`]).
static FORK_CHILD: AtomicBool = AtomicBool::new(false);

/// The process's physical footprint in bytes: what the system charges it for,
/// without the reclaimable pages that resident size still counts.
pub fn process_footprint() -> Option<u64> {
    #[cfg(target_os = "macos")]
    {
        /// `struct rusage_info_v0` from `<sys/resource.h>`: a 16-byte UUID,
        /// then `ri_user_time` .. `ri_proc_exit_abstime`.
        #[repr(C)]
        struct RusageInfoV0 {
            uuid: [u8; 16],
            fields: [u64; 10],
        }
        const RI_PHYS_FOOTPRINT: usize = 7;
        const RUSAGE_INFO_V0: i32 = 0;
        unsafe extern "C" {
            fn proc_pid_rusage(pid: i32, flavor: i32, buffer: *mut RusageInfoV0) -> i32;
        }
        let mut info = std::mem::MaybeUninit::<RusageInfoV0>::uninit();
        // SAFETY: the buffer has the layout the flavor writes, for our own pid.
        let done = unsafe { proc_pid_rusage(std::process::id() as i32, RUSAGE_INFO_V0, info.as_mut_ptr()) };
        // SAFETY: filled in when the call succeeds.
        (done == 0).then(|| unsafe { info.assume_init() }.fields[RI_PHYS_FOOTPRINT])
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// The member payloads of one disposed realm (`EngineInner::retired_members`).
struct RetiredMembers {
    /// The realm's global object.
    global: sys::JSWeakRef,
    payloads: Vec<Box<class::MemberPayload>>,
}

impl EngineInner {
    /// The bytecode cache, for a source of `len` bytes that it handles.
    /// None while coverage is on: code is then compiled with counters, which
    /// cached code does not have, and must not be written as an entry.
    pub(crate) fn bytecode_cache_for(&self, len: usize) -> Option<Arc<crate::BytecodeCache>> {
        let cache = self.bytecode_cache.borrow();
        let cache = cache.as_ref()?;
        (cache.handles(len) && self.coverage_users.get() == 0).then(|| cache.clone())
    }

    /// Takes the member payloads of a realm being disposed, whose global
    /// object `global` is still alive: they go with it (see
    /// `retired_members`), or with the engine when no weak handle can watch
    /// it.
    pub(crate) fn retire_members(&self, global: sys::JSObjectRef, payloads: Vec<Box<class::MemberPayload>>) {
        if payloads.is_empty() {
            return;
        }
        match sys::spi::get().weak() {
            Some((create, _, _)) if !global.is_null() && !self.is_shut_down() => {
                // SAFETY: a live object of this engine's VM.
                let weak = unsafe { create(self.group, global) };
                self.retired_members.borrow_mut().push(RetiredMembers { global: weak, payloads });
            }
            _ => self.member_payloads.borrow_mut().extend(payloads),
        }
    }

    /// Frees the member payloads of disposed realms whose global object the
    /// collector found dead: no function that holds one is alive to be
    /// called. Without this, every realm that installed an interface kept
    /// 48 bytes per member for the engine's life (about 250 members, 12 KB,
    /// for a realm whose script read `document`, every navigation). A safe
    /// point: after a task, after a settle.
    pub(crate) fn release_dead_members(&self) {
        self.release_dead_lingering();
        let Ok(mut retired) = self.retired_members.try_borrow_mut() else { return };
        if retired.is_empty() || self.is_shut_down() {
            return;
        }
        let Some((_, release, get)) = sys::spi::get().weak() else { return };
        let mut dead = Vec::new();
        retired.retain_mut(|r| {
            // SAFETY: handles owned here, released once.
            if !unsafe { get(r.global) }.is_null() {
                return true;
            }
            unsafe { release(self.group, r.global) };
            dead.push(std::mem::take(&mut r.payloads));
            false
        });
        drop(retired);
        drop(dead);
    }

    /// Disposes the lingering realms whose global object died.
    fn release_dead_lingering(&self) {
        if self.is_shut_down() || callback_tls().depth.get() > 0 {
            return;
        }
        let dead: Vec<Rc<RealmInner>> = {
            let Ok(mut lingering) = self.lingering.try_borrow_mut() else { return };
            if lingering.is_empty() {
                return;
            }
            let (dead, kept) = std::mem::take(&mut *lingering).into_iter().partition(|r| r.global_dead());
            *lingering = kept;
            dead
        };
        for realm in &dead {
            realm.dispose();
        }
    }

    /// The realms lingering now (`Realm::linger`).
    pub(crate) fn lingering_count(&self) -> usize {
        self.lingering.borrow().len()
    }

    /// The payloads waiting for their realm's global to die (tests).
    #[cfg(test)]
    pub(crate) fn retired_payloads(&self) -> impl Iterator<Item = *const class::MemberPayload> {
        let retired = self.retired_members.borrow();
        let all: Vec<_> = retired.iter().flat_map(|r| r.payloads.iter().map(|p| &**p as *const _)).collect();
        all.into_iter()
    }

    /// The retired payloads' handles go before the VM; the payloads stay
    /// with the engine (engine shutdown).
    fn release_retired_members(&self) {
        let retired = std::mem::take(&mut *self.retired_members.borrow_mut());
        let Some((_, release, _)) = sys::spi::get().weak() else { return };
        let mut kept = self.member_payloads.borrow_mut();
        for r in retired {
            // SAFETY: handles owned here; the VM is still alive.
            unsafe { release(self.group, r.global) };
            kept.extend(r.payloads);
        }
    }

    pub(crate) fn group(&self) -> sys::JSContextGroupRef {
        self.group
    }
    /// The shared COOP flag array `[on]`, made in the root context on first use (page script cannot
    /// reach it) and protected for the engine's lifetime.
    pub(crate) fn coop_flag(&self) -> sys::JSObjectRef {
        if self.coop_flag.get().is_null() {
            let root = self.root_ctx();
            // SAFETY: the root context is live; the array is protected for the engine's lifetime.
            unsafe {
                let on = sys::JSValueMakeBoolean(root, self.coop_on.get());
                let array = sys::JSObjectMakeArray(root, 1, &on, std::ptr::null_mut());
                sys::JSValueProtect(root, array as sys::JSValueRef);
                self.coop_flag.set(array);
            }
        }
        self.coop_flag.get()
    }
    pub(crate) fn root_ctx(&self) -> sys::JSContextRef {
        self.root as sys::JSContextRef
    }
    #[inline]
    pub(crate) fn empty_string(&self) -> sys::JSValueRef {
        self.empty_string
    }
    pub(crate) fn hooks(&self) -> Option<Rc<dyn EngineHooks>> {
        self.hooks.borrow().clone()
    }
    /// Whether callbacks may still use this engine (what `current_inner`
    /// checks before handing it out).
    pub(crate) fn is_live(&self) -> bool {
        !self.is_shut_down() && !self.owner_dropped.get()
    }

    pub(crate) fn is_shut_down(&self) -> bool {
        self.shut_down.get()
    }

    /// [`Engine::drain_finalized`]: the finalized payloads dropped, dead
    /// interned strings swept, dead realms' member payloads freed.
    pub(crate) fn drain_finalized(&self) -> usize {
        let n = class::drain_finalized(self);
        crate::interned::sweep_realms(self, false);
        self.release_dead_members();
        n
    }

    /// Payloads of finalized wrappers waiting for [`Self::drain_finalized`].
    pub(crate) fn pending_finalizers(&self) -> usize {
        self.finalized.len() + self.dead_tracked()
    }

    /// Dead owned wrappers whose payloads the collector holds for
    /// `class::drain_tracked`.
    #[inline]
    pub(crate) fn dead_tracked(&self) -> usize {
        let counter = self.dead_tracked.get();
        if counter.is_null() {
            return 0;
        }
        // SAFETY: the live group's counter (nulled before the VM is released).
        unsafe { (*counter).load(std::sync::atomic::Ordering::Relaxed) }
    }

    /// Finds the realm owning global context `global`.
    pub(crate) fn realm_for_global(&self, global: sys::JSGlobalContextRef) -> Option<Rc<RealmInner>> {
        self.realms.borrow().get(&(global as usize)).and_then(Weak::upgrade)
    }

    /// Finds a live realm by id (`Realm::by_id` only: this walks the map).
    pub(crate) fn realm_by_id(&self, id: crate::RealmId) -> Option<Rc<RealmInner>> {
        self.realms.borrow().values().filter_map(Weak::upgrade).find(|r| r.id == id && !r.is_lingering())
    }

    /// The live realms, in creation order.
    pub(crate) fn live_realms(&self) -> Vec<Rc<RealmInner>> {
        let mut realms: Vec<Rc<RealmInner>> =
            self.realms.borrow().values().filter_map(Weak::upgrade).filter(|r| !r.is_lingering()).collect();
        realms.sort_by_key(|r| r.id);
        realms
    }

    /// Disposes every realm, destroys the VM (running all remaining finalizers)
    /// and drops their payloads. Payload-owned `Persistent`s may keep this
    /// struct alive, but never the VM: after shutdown they are inert.
    ///
    /// Refused while any `Realm` handle is alive: every `Scope`, `Value`,
    /// `Object` and `Unwrapped` borrows one, so none can outlive the VM. A
    /// refused shutdown runs again when the last realm (which holds this
    /// struct) is dropped.
    fn shutdown(&self) {
        if self.shut_down.get() {
            return;
        }
        // Lingering realms hold the engine: end them first.
        let lingering = std::mem::take(&mut *self.lingering.borrow_mut());
        for r in &lingering {
            r.dispose();
        }
        drop(lingering);
        let realm_alive = self.realms.borrow().values().any(|r| r.strong_count() > 0);
        if realm_alive || (self.is_current() && callback_tls().depth.get() > 0) {
            return;
        }
        let realms = self.live_realms();
        for r in &realms {
            r.dispose();
        }
        drop(realms);
        class::drain_finalized(self);
        self.collections.release(self.group);
        self.release_retired_members();
        // Owned wrappers have no finalizer: their payloads are taken from the
        // collector's list, the live ones' too.
        class::drain_tracked(self, true);
        self.dead_tracked.set(std::ptr::null());
        self.shut_down.set(true);
        // SAFETY: no realm, scope or callback remains; the root context and
        // group are owned here. Releasing the group destroys the VM, which
        // finalizes every remaining object (including protected ones).
        unsafe {
            if self.caps.termination {
                if let Some(clear) = sys::spi::get().clear_execution_time_limit {
                    clear(self.group);
                }
            }
            // No callback runs once this returns (JavaScriptCore calls it under the lock that
            // unregistering takes), so the waker can go.
            if self.deferred_waker.borrow().is_some() {
                if let Some(set) = sys::spi::get().set_deferred_work_callback {
                    set(self.group, None, std::ptr::null_mut());
                }
            }
            drop(self.deferred_waker.take());
            if self.cross_origin_proxy_delegate.borrow().is_some() {
                if let Some(set) = sys::spi::get().set_cross_origin_global_proxy_delegate_callback {
                    set(self.group, None, std::ptr::null_mut());
                }
            }
            drop(self.cross_origin_proxy_delegate.take());
            sys::JSGlobalContextRelease(self.root);
            sys::JSContextGroupRelease(self.group);
        }
        let was_current = self.is_current();
        class::drain_finalized(self);
        loop {
            let orphaned = std::mem::take(&mut *self.orphaned.borrow_mut());
            if orphaned.is_empty() {
                break;
            }
            for h in orphaned {
                let h = h as *mut class::Header;
                // SAFETY: handed over once by `class::drain_tracked`; the VM
                // that held their objects is gone.
                unsafe { ((*h).drop_fn)(h) };
            }
        }
        self.classes.borrow_mut().release_all();
        self.hook_state.placeholders.set(0);
        // Payload destructors above may have created a new engine on this
        // thread: only clear the thread state if it still refers to us.
        if was_current && self.is_current() {
            let _ = CURRENT.try_with(|c| *c.borrow_mut() = Weak::new());
            callback_tls().terminating.set(false);
        }
    }

    /// Whether this thread's current-engine slot refers to this engine.
    fn is_current(&self) -> bool {
        CURRENT.try_with(|c| std::ptr::eq(c.borrow().as_ptr(), self)).unwrap_or(false)
    }
}

/// What [`Engine::set_deferred_work_waker`] keeps.
type DeferredWaker = Box<dyn Fn() + Send + Sync>;

/// Patch 0040's deferred work callback; `info` is the engine's [`DeferredWaker`].
unsafe extern "C" fn deferred_work_wake(info: *mut std::ffi::c_void) {
    // SAFETY: `info` is the waker `set_deferred_work_waker` registered, alive until unregistered.
    let wake = unsafe { &*(info as *const DeferredWaker) };
    wake();
}

/// What [`Engine::set_cross_origin_proxy_delegate`] keeps.
type CrossOriginProxyDelegate = Box<dyn for<'s> Fn(&Scope<'s>, Object<'s>, &Realm) -> Option<Object<'s>>>;

/// Patch 0057's cross-origin `JSGlobalProxy` delegate callback; `info` is [`CrossOriginProxyDelegate`].
unsafe extern "C" fn cross_origin_proxy_delegate_trampoline(
    caller_ctx: sys::JSContextRef,
    proxy: sys::JSObjectRef,
    target_global: sys::JSContextRef,
    info: *mut std::ffi::c_void,
) -> sys::JSObjectRef {
    if caller_ctx.is_null() || proxy.is_null() || target_global.is_null() || info.is_null() {
        return std::ptr::null_mut();
    }
    let Some(caller_inner) = find_realm_for_global(caller_ctx as sys::JSGlobalContextRef) else {
        return std::ptr::null_mut();
    };
    let Some(target_inner) = find_realm_for_global(target_global as sys::JSGlobalContextRef) else {
        return std::ptr::null_mut();
    };
    let caller_realm = Realm { inner: caller_inner };
    let target_realm = Realm { inner: target_inner };
    let Ok(scope) = caller_realm.scope() else {
        return std::ptr::null_mut();
    };
    let proxy_obj = unsafe { Object::from_raw(scope.ctx, proxy) };
    let cb = unsafe { &*(info as *const CrossOriginProxyDelegate) };
    match cb(&scope, proxy_obj, &target_realm) {
        Some(delegate) => delegate.raw,
        None => std::ptr::null_mut(),
    }
}

impl Drop for EngineInner {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Per-thread callback state, one thread-local (each access is a runtime
/// lookup on macOS, and a native callback reads these several times).
/// Direct-mapped const-TLS cache size for `string::atom_raw` (power of 2).
pub(crate) const ATOM_CACHE_SIZE: usize = 64;

/// Cached `(name_ptr, name_len) -> JSStringRef` entry (valid for the thread's
/// lifetime because `string::ATOMS` never evicts).
#[derive(Clone, Copy)]
pub(crate) struct AtomCacheEntry {
    pub ptr: usize,
    pub len: usize,
    pub raw: sys::JSStringRef,
}

impl AtomCacheEntry {
    const EMPTY: AtomCacheEntry = AtomCacheEntry { ptr: 0, len: 0, raw: std::ptr::null_mut() };
}

pub(crate) struct CallbackTls {
    /// Native callback nesting depth on this thread (0 = called from Rust).
    pub depth: Cell<u32>,
    /// A termination is propagating through the VM on this thread.
    pub terminating: Cell<bool>,
    /// An Objective-C autorelease pool is active on this thread (macOS system JSC).
    pub pool_active: Cell<bool>,
    /// Context of the innermost Rust-to-JavaScript entry (script evaluation
    /// or a call from native code) still running, null when none is: the
    /// realm whose script is running, which the embedder reads as the
    /// incumbent realm (`window.postMessage`'s source). See [`entry_realm`].
    pub entry: Cell<sys::JSContextRef>,
    /// Entries are being logged ([`record_entries`]): a JS Self-Profiling `Profiler` runs on this thread.
    recording: Cell<bool>,
    entered_last: Cell<usize>,
    creation_turn_observed: Cell<bool>,
    creation_turn: Cell<u64>,
    /// Fast direct-mapped cache for `string::atom_raw_with`, avoiding non-const
    /// TLS + `RefCell::borrow` + `FxHashMap` on repeated static property keys.
    pub(crate) atom_cache: std::cell::UnsafeCell<[AtomCacheEntry; ATOM_CACHE_SIZE]>,
}

thread_local! {
    static CURRENT: RefCell<Weak<EngineInner>> = const { RefCell::new(Weak::new()) };
    static DETACHED: RefCell<Vec<Weak<EngineInner>>> = const { RefCell::new(Vec::new()) };
    static CALLBACK: CallbackTls =
        const { CallbackTls {
            depth: Cell::new(0), terminating: Cell::new(false), pool_active: Cell::new(false),
            entry: Cell::new(std::ptr::null()),
            recording: Cell::new(false),
            entered_last: Cell::new(0),
            creation_turn_observed: Cell::new(false), creation_turn: Cell::new(1),
            atom_cache: std::cell::UnsafeCell::new([AtomCacheEntry::EMPTY; ATOM_CACHE_SIZE]),
        } };
    /// Asked at each watchdog poll while JavaScript runs on this thread;
    /// returning true terminates it (see [`Engine::set_interrupt_check`]).
    static INTERRUPT_CHECK: RefCell<Option<Rc<dyn Fn() -> bool>>> = const { RefCell::new(None) };
}

/// Marks a Rust-to-JavaScript entry in `ctx` for its duration (see
/// [`CallbackTls::entry`]). One thread-local swap on entry and one on exit.
pub(crate) struct EntryGuard {
    outer: sys::JSContextRef,
    tls: &'static CallbackTls,
}

impl EntryGuard {
    #[inline]
    pub(crate) fn enter(ctx: sys::JSContextRef) -> Self {
        Self::enter_with(ctx, callback_tls())
    }

    #[inline]
    pub(crate) fn enter_with(ctx: sys::JSContextRef, tls: &'static CallbackTls) -> Self {
        if tls.entered_last.get() != ctx as usize {
            note_entered(ctx, tls);
        }
        let outer = tls.entry.replace(ctx);
        if tls.recording.get() {
            log_entry(ctx);
        }
        Self { outer, tls }
    }
}

thread_local! {
    /// While [`record_entries`] is on: when the running entry changed, as (monotonic seconds, global context
    /// address of the entered realm, 0 for none). Bounded.
    static ENTRY_LOG: RefCell<Vec<(f64, Option<crate::RealmId>)>> = const { RefCell::new(Vec::new()) };
}

/// The most changes kept between two [`take_entry_log`] calls.
const ENTRY_LOG_MAX: usize = 1 << 16;

fn log_entry(ctx: sys::JSContextRef) {
    // The realm is found now, while its context is live: an address looked up at drain time could belong to a realm
    // made since (a freed context's address can be reused), and old samples would go to the new one.
    let global = if ctx.is_null() {
        None
    } else {
        // SAFETY: `ctx` is a live context (the one being entered).
        let global = unsafe { sys::JSContextGetGlobalContext(ctx) };
        current_inner().and_then(|e| e.realm_for_global(global)).map(|r| r.id)
    };
    let now = crate::sampling::monotonic_seconds();
    let _ = ENTRY_LOG.try_with(|log| {
        let mut log = log.borrow_mut();
        // The same realm again (a nested entry of the realm already running) changes nothing.
        if log.last().is_some_and(|(_, last)| *last == global) {
            return;
        }
        if log.len() >= ENTRY_LOG_MAX {
            log.drain(..ENTRY_LOG_MAX / 2);
        }
        log.push((now, global));
    });
}

/// Starts or stops logging which realm's script is entered, for JS Self-Profiling: the sampler sees the whole
/// thread, and a sample belongs to the realm that was running at its time ([`take_entry_log`]). Off: one
/// thread-local flag read per entry. Turning it on logs the entry running now; turning it off forgets the log.
pub fn record_entries(on: bool) {
    let tls = callback_tls();
    if tls.recording.replace(on) == on {
        return;
    }
    let _ = ENTRY_LOG.try_with(|log| log.borrow_mut().clear());
    if on {
        log_entry(tls.entry.get());
    }
}

/// The entry changes logged since the last call (the last one stays as the next call's first), oldest first, as
/// (monotonic seconds, the realm entered from then on: `None` for no script or a realm that is gone).
pub fn take_entry_log() -> Vec<(f64, Option<crate::RealmId>)> {
    ENTRY_LOG
        .try_with(|log| {
            let mut log = log.borrow_mut();
            let all = log.clone();
            let keep = log.len().saturating_sub(1);
            log.drain(..keep);
            all
        })
        .unwrap_or_default()
}

/// Whether [`record_entries`] is on for this thread.
pub fn recording_entries() -> bool {
    callback_tls().recording.get()
}

thread_local! {
    /// The contexts native code entered (a Rust-to-JavaScript call) since [`reset_entered`], by
    /// address: which documents' script ran in a task (long task and long animation frame
    /// attribution). Bounded.
    static ENTERED: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
}

/// The most contexts remembered between two [`reset_entered`] calls (more than a page set has).
const ENTERED_MAX: usize = 64;

#[cold]
#[inline(never)]
fn note_entered(ctx: sys::JSContextRef, tls: &CallbackTls) {
    let ctx = ctx as usize;
    tls.entered_last.set(ctx);
    let _ = ENTERED.try_with(|list| {
        let mut list = list.borrow_mut();
        if list.len() < ENTERED_MAX && !list.contains(&ctx) {
            list.push(ctx);
        }
    });
}

/// Forgets which contexts were entered ([`Realm::entered_since_reset`]): the embedder calls it
/// at the boundaries of the units of work it attributes script to (event-loop tasks).
pub fn reset_entered() {
    let _ = SETTLES.try_with(|list| list.borrow_mut().clear());
    callback_tls().entered_last.set(0);
    let _ = ENTERED.try_with(|list| list.borrow_mut().clear());
}

/// Whether JavaScript is running on this thread under a native-to-JavaScript entry (a script, a
/// callback or a promise settlement the embedder started): a call made now is nested in it, not an
/// entry point of its own (Long Animation Frames records only entry points).
pub fn in_script() -> bool {
    !callback_tls().entry.get().is_null()
}

/// A promise settled natively (a `Deferred` resolved or rejected from outside script): the
/// reactions it queued ran when the call returned (JavaScriptCore's microtask checkpoint), so the
/// span is the time of the continuation, which Long Animation Frames report as a
/// `resolve-promise` / `reject-promise` script. Only spans of [`SETTLE_SPAN_MIN`] or more are kept.
#[derive(Clone, Copy)]
pub struct SettleSpan {
    pub reject: bool,
    pub start: std::time::Instant,
    pub end: std::time::Instant,
}

/// The shortest settle span kept (Long Animation Frames drop scripts under 5 ms).
const SETTLE_SPAN_MIN: std::time::Duration = std::time::Duration::from_millis(5);
/// The most spans kept between two [`reset_entered`] calls.
const SETTLE_SPANS_MAX: usize = 32;

thread_local! {
    static SETTLES: RefCell<Vec<(usize, SettleSpan)>> = const { RefCell::new(Vec::new()) };
}

/// Runs a native promise settlement `f` in context `ctx`, keeping its span when it is an entry
/// point and took long enough.
pub(crate) fn timed_settle<R>(ctx: sys::JSContextRef, reject: bool, f: impl FnOnce() -> R) -> R {
    if in_script() {
        return f();
    }
    let start = std::time::Instant::now();
    let out = f();
    let end = std::time::Instant::now();
    if end.saturating_duration_since(start) >= SETTLE_SPAN_MIN {
        let _ = SETTLES.try_with(|list| {
            let mut list = list.borrow_mut();
            if list.len() < SETTLE_SPANS_MAX {
                list.push((ctx as usize, SettleSpan { reject, start, end }));
            }
        });
    }
    out
}

/// Takes the settle spans of context `ctx` (see [`SettleSpan`]).
pub(crate) fn take_settle_spans(ctx: sys::JSContextRef) -> Vec<SettleSpan> {
    let ctx = ctx as usize;
    SETTLES
        .try_with(|list| {
            let mut list = list.borrow_mut();
            if list.is_empty() {
                return Vec::new();
            }
            let (mine, rest): (Vec<_>, Vec<_>) = list.drain(..).partition(|(c, _)| *c == ctx);
            *list = rest;
            mine.into_iter().map(|(_, span)| span).collect()
        })
        .unwrap_or_default()
}

/// Whether native code entered any context since [`reset_entered`]: one thread-local length read, no
/// allocation. False means no document's script ran (the embedder's per-task bookkeeping can stop there).
pub fn entered_any() -> bool {
    ENTERED.try_with(|list| !list.borrow().is_empty()).unwrap_or(false)
}

/// Whether native code entered the context `ctx` since [`reset_entered`].
pub(crate) fn entered_since_reset(ctx: sys::JSContextRef) -> bool {
    let ctx = ctx as usize;
    ENTERED.try_with(|list| list.borrow().contains(&ctx)).unwrap_or(false)
}

impl Drop for EntryGuard {
    #[inline]
    fn drop(&mut self) {
        let tls = self.tls;
        tls.entry.set(self.outer);
        if tls.recording.get() {
            log_entry(self.outer);
        }
        if self.outer.is_null() && tls.creation_turn_observed.replace(false) {
            tls.creation_turn.set(tls.creation_turn.get().wrapping_add(1));
        }
    }
}

/// Identifies the current outer script invocation, including its JSC microtask checkpoint.
pub fn script_entry_turn() -> Option<u64> {
    let tls = callback_tls();
    if tls.entry.get().is_null() {
        return None;
    }
    tls.creation_turn_observed.set(true);
    Some(tls.creation_turn.get())
}

/// The realm of the innermost script evaluation or native-to-JavaScript call
/// still running on this thread: inside a native callback, the realm whose
/// script (or event listener, timer, ...) led to the call. It approximates
/// HTML's incumbent realm; a JavaScript function of another realm called
/// directly from JavaScript does not change it. `None` outside JavaScript.
pub fn entry_realm() -> Option<crate::Realm> {
    let ctx = callback_tls().entry.get();
    if ctx.is_null() {
        return None;
    }
    crate::realm::realm_for_ctx(ctx).map(|inner| crate::Realm { inner })
}

/// The live engine whose VM `ctx` belongs to, even if its owner was dropped
/// (for rooting values of a still-referenced realm).
pub(crate) fn engine_for_ctx(ctx: sys::JSContextRef) -> Option<Rc<EngineInner>> {
    // SAFETY: ctx is a live context passed by the caller.
    let group = unsafe { sys::JSContextGetGroup(ctx) };
    let matches = |e: &Rc<EngineInner>| !e.is_shut_down() && e.group == group;
    if let Some(e) = CURRENT
        .try_with(|c| c.borrow().upgrade())
        .ok()
        .flatten()
        .filter(&matches)
    {
        return Some(e);
    }
    DETACHED
        .try_with(|d| d.borrow().iter().filter_map(Weak::upgrade).find(|e| matches(e)))
        .ok()
        .flatten()
}

thread_local! {
    /// How many times this thread's watchdog terminated running script.
    static TERMINATIONS: Cell<u64> = const { Cell::new(0) };
}

/// How many times the watchdog terminated script on this thread (a count, never reset): a caller
/// that ran script compares it before and after to learn whether the script was cut short.
pub fn terminations() -> u64 {
    TERMINATIONS.with(Cell::get)
}

/// How much of the stack below the caller [`clear_dead_stack`] overwrites: more than the proof's
/// frames use (browser threads have 8 MiB, test threads 2 MiB).
const DEAD_STACK_BYTES: usize = 128 * 1024;

/// Overwrites the dead part of this thread's stack, the part the next calls' frames are made
/// over (see [`Engine::recycle`]).
#[inline(never)]
fn clear_dead_stack() {
    let mut zeroes = [0u8; DEAD_STACK_BYTES];
    std::hint::black_box(&mut zeroes);
}

/// A word of the thread's stack that equals the address of a realm this engine made and
/// disposed ([`Engine::stack_words_naming_realms`]).
#[derive(Clone, Debug)]
pub(crate) struct StackWord {
    /// Bytes above the address the scan started from.
    pub(crate) offset: usize,
    /// The address the word holds.
    pub(crate) value: usize,
    /// The function whose frame holds the word, as `symbol+offset` of the return address its callee's
    /// frame record holds (mangled, from the frame-pointer chain); `None` where the chain is not usable.
    pub(crate) frame: Option<String>,
}

/// The highest address of the current thread's stack.
fn thread_stack_high() -> Option<usize> {
    #[cfg(target_os = "macos")]
    {
        // SAFETY: plain query of the calling thread.
        let high = unsafe { libc::pthread_get_stackaddr_np(libc::pthread_self()) } as usize;
        (high != 0).then_some(high)
    }
    #[cfg(target_os = "linux")]
    {
        // SAFETY: an attribute object made, read and destroyed here, for the calling thread.
        unsafe {
            let mut attr: libc::pthread_attr_t = std::mem::zeroed();
            if libc::pthread_getattr_np(libc::pthread_self(), &mut attr) != 0 {
                return None;
            }
            let (mut base, mut size) = (std::ptr::null_mut::<libc::c_void>(), 0usize);
            let ok = libc::pthread_attr_getstack(&attr, &mut base, &mut size) == 0;
            libc::pthread_attr_destroy(&mut attr);
            ok.then(|| base as usize + size)
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        None
    }
}

/// The frame pointer of the caller of the function this is inlined into (0 where unknown).
#[inline(always)]
fn frame_pointer() -> usize {
    #[cfg(target_arch = "aarch64")]
    {
        let fp: usize;
        // SAFETY: reads a register.
        unsafe { std::arch::asm!("mov {}, x29", out(reg) fp, options(nomem, nostack, preserves_flags)) };
        fp
    }
    #[cfg(target_arch = "x86_64")]
    {
        let fp: usize;
        // SAFETY: reads a register.
        unsafe { std::arch::asm!("mov {}, rbp", out(reg) fp, options(nomem, nostack, preserves_flags)) };
        fp
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    {
        0
    }
}

/// `symbol+offset` of the code address `pc`.
#[cfg(unix)]
fn symbolize(pc: usize) -> Option<String> {
    // SAFETY: `dladdr` only reads the loaded images' tables.
    unsafe {
        let mut info: libc::Dl_info = std::mem::zeroed();
        if libc::dladdr(pc as *const libc::c_void, &mut info) == 0 {
            return None;
        }
        if info.dli_sname.is_null() {
            return Some(format!("{:#x}", pc.wrapping_sub(info.dli_fbase as usize)));
        }
        let name = std::ffi::CStr::from_ptr(info.dli_sname).to_string_lossy();
        Some(format!("{name}+{:#x}", pc.wrapping_sub(info.dli_saddr as usize)))
    }
}

#[cfg(not(unix))]
fn symbolize(_pc: usize) -> Option<String> {
    None
}

/// The words of this thread's stack from `from` (an address in a frame of the caller) to the stack's
/// base that are in `known`. Not inlined, so its own frame is below `from`.
#[inline(never)]
fn scan_stack_for(from: usize, known: &rustc_hash::FxHashSet<usize>) -> Vec<StackWord> {
    let mut found = Vec::new();
    let Some(high) = thread_stack_high() else { return found };
    let start = (from + 7) & !7;
    if known.is_empty() || start >= high {
        return found;
    }
    // The chain of frame records (saved frame pointer, return address) from this frame upward.
    let mut chain: Vec<(usize, usize)> = Vec::new();
    let mut record = frame_pointer();
    // A frame pointer register need not hold a frame pointer (a build without frame pointers keeps any
    // value there): a record is followed only while it lies inside this thread's stack, at or above this
    // function's stack pointer and wholly below the stack's base, so no address outside the stack is ever read.
    let low = stack_pointer(); // this function's own frame: the chain starts in it, below the scan's start
    let inside = |record: usize| record >= low && record % 8 == 0 && record.checked_add(16).is_some_and(|end| end <= high);
    while inside(record) && chain.len() < 512 {
        // SAFETY: inside the stack (checked above), aligned: a frame record or, where frames keep no
        // pointer, some word of the stack (read only; a wrong chain only gives a wrong name).
        let (next, ret) = unsafe { (std::ptr::read_volatile(record as *const usize), std::ptr::read_volatile((record + 8) as *const usize)) };
        chain.push((record, ret));
        if next <= record {
            break;
        }
        record = next;
    }
    let mut at = start;
    while at + 8 <= high {
        // SAFETY: within this thread's stack, which is mapped to its base.
        let word = unsafe { std::ptr::read_volatile(at as *const usize) };
        if known.contains(&word) {
            let frame = chain
                .iter()
                .position(|(record, _)| *record + 16 > at)
                .and_then(|k| k.checked_sub(1))
                .and_then(|k| symbolize(chain[k].1));
            found.push(StackWord { offset: at - from, value: word, frame });
        }
        at += 8;
    }
    found
}

/// The stack pointer of the function this is inlined into: everything the function's callees use is below it.
#[inline(always)]
fn stack_pointer() -> usize {
    #[cfg(target_arch = "aarch64")]
    {
        let sp: usize;
        // SAFETY: reads a register.
        unsafe { std::arch::asm!("mov {}, sp", out(reg) sp, options(nomem, nostack, preserves_flags)) };
        sp
    }
    #[cfg(target_arch = "x86_64")]
    {
        let sp: usize;
        // SAFETY: reads a register.
        unsafe { std::arch::asm!("mov {}, rsp", out(reg) sp, options(nomem, nostack, preserves_flags)) };
        sp
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    {
        let here = 0u8;
        std::hint::black_box(&here) as *const u8 as usize
    }
}

/// What [`Engine::take_refusal_detail`] says about `words`.
fn describe_stack_words(words: &[StackWord]) -> String {
    if words.is_empty() {
        return "no stack word names a realm of this engine: something else keeps the global object alive".to_owned();
    }
    let mut text = format!("{} stack word(s) name a realm of this engine that is gone, keeping its global object alive:", words.len());
    for w in words.iter().take(8) {
        text.push_str(&format!(
            " [{:#x} at +{:#x} in {}]",
            w.value,
            w.offset,
            w.frame.as_deref().unwrap_or("a frame of unknown function")
        ));
    }
    if words.len() > 8 {
        text.push_str(&format!(" ... and {} more", words.len() - 8));
    }
    text
}

/// The thread's callback state, as a reference that outlives the call. The
/// cells have no destructor and live as long as the thread, which the caller
/// is on.
pub(crate) fn callback_tls() -> &'static CallbackTls {
    // SAFETY: a const-initialized thread-local without a destructor is never
    // deallocated while the thread runs; the reference is used only on it.
    CALLBACK.with(|c| unsafe { &*(c as *const CallbackTls) })
}

/// Tells the thread's engine whether some document names a COOP reporting endpoint: the WindowProxy
/// helpers report cross-window property accesses only while it is on.
pub fn set_coop_reporting(on: bool) {
    let Some(e) = current_inner() else { return };
    e.coop_on.set(on);
    let flag = e.coop_flag.get();
    if !flag.is_null() {
        let root = e.root_ctx();
        // SAFETY: the engine's live flag array, written in the root context.
        unsafe { sys::JSObjectSetPropertyAtIndex(root, flag, 0, sys::JSValueMakeBoolean(root, on), std::ptr::null_mut()) };
    }
}

pub(crate) fn current_inner() -> Option<Rc<EngineInner>> {
    CURRENT.try_with(|c| c.borrow().upgrade()).ok().flatten().filter(|e| !e.is_shut_down() && !e.owner_dropped.get())
}

pub(crate) fn find_realm_for_global(global: sys::JSGlobalContextRef) -> Option<Rc<crate::realm::RealmInner>> {
    if let Some(e) = current_inner() {
        if let Some(r) = e.realm_for_global(global) {
            return Some(r);
        }
    }
    DETACHED
        .try_with(|list| {
            let mut list = list.borrow_mut();
            list.retain(|w| w.strong_count() > 0);
            for w in list.iter() {
                if let Some(e) = w.upgrade() {
                    if !e.is_shut_down() && !e.owner_dropped.get() {
                        if let Some(r) = e.realm_for_global(global) {
                            return Some(r);
                        }
                    }
                }
            }
            None
        })
        .ok()
        .flatten()
}

pub(crate) fn find_realm_by_id(id: crate::realm::RealmId) -> Option<Rc<crate::realm::RealmInner>> {
    if let Some(e) = current_inner() {
        if let Some(r) = e.realm_by_id(id) {
            return Some(r);
        }
    }
    DETACHED
        .try_with(|list| {
            let mut list = list.borrow_mut();
            list.retain(|w| w.strong_count() > 0);
            for w in list.iter() {
                if let Some(e) = w.upgrade() {
                    if !e.is_shut_down() && !e.owner_dropped.get() {
                        if let Some(r) = e.realm_by_id(id) {
                            return Some(r);
                        }
                    }
                }
            }
            None
        })
        .ok()
        .flatten()
}

/// The JavaScript engine of the current thread.
///
/// At most one engine may be alive per thread: values, wrappers and callbacks
/// locate their engine through thread-local state. `Engine` is `!Send`/`!Sync`
/// and the unique owner: dropping it destroys the VM once no `Realm` handle
/// remains (immediately, if the embedder dropped its realms first).
pub struct Engine {
    pub(crate) inner: Rc<EngineInner>,
}

impl Drop for Engine {
    fn drop(&mut self) {
        // If realms are still referenced, teardown is deferred until the last
        // one goes away; meanwhile a new engine may be created on the thread.
        self.inner.owner_dropped.set(true);
        self.inner.shutdown();
    }
}

impl Engine {
    /// Creates the engine for this thread.
    pub fn new() -> Result<Engine, JsError> {
        Self::new_with_current(true)
    }

    /// Creates an isolated engine on this thread (its own `JSContextGroup` and microtask queue)
    /// without replacing the thread's current engine (used by `CSS.layoutWorklet`).
    pub fn new_detached() -> Result<Engine, JsError> {
        Self::new_with_current(false)
    }

    fn new_with_current(set_current: bool) -> Result<Engine, JsError> {
        configure_process();
        if set_current && current_inner().is_some() {
            return Err(JsError::Type("a JavaScript engine already exists on this thread".into()));
        }
        // A previous engine whose owner was dropped but whose realms are still
        // referenced keeps running until they go; it is no longer "current".
        let caps = Capabilities::detect();
        if !caps.weak_refs {
            return Err(JsError::Unsupported(&"JSWeak (wrapper identity maps)"));
        }
        // SAFETY: plain object creation; ownership tracked by EngineInner.
        let (group, root, empty_string) = unsafe {
            let group = sys::JSContextGroupCreate();
            let root = sys::JSGlobalContextCreateInGroup(group, std::ptr::null());
            crate::value::verify_immediates(root);
            sys::value::init(root);
            let empty_js = sys::JSStringCreateWithUTF8CString(c"".as_ptr());
            let empty_string = sys::JSValueMakeString(root, empty_js);
            sys::JSStringRelease(empty_js);
            sys::JSValueProtect(root, empty_string);
            (group, root, empty_string)
        };
        let terminate = Arc::new(TerminateState { requested: AtomicBool::new(false), ever: AtomicBool::new(false) });
        let inner = Rc::new(EngineInner {
            group,
            root,
            empty_string,
            caps,
            classes: RefCell::new(ClassRegistry::new()),
            realms: RefCell::new(rustc_hash::FxHashMap::default()),
            hooks: RefCell::new(None),
            next_realm_id: Cell::new(1),
            terminate: terminate.clone(),
            watchdog_armed: Cell::new(false),
            interrupt_check_active: Cell::new(false),
            terminate_handle_issued: Cell::new(false),
            finalized: Arc::new(class::FinalizeQueue::default()),
            orphaned: RefCell::new(Vec::new()),
            dead_tracked: Cell::new(match sys::spi::get().tracked() {
                // SAFETY: the group just made; the address lives as long as it.
                Some(tracked) => unsafe { (tracked.dead_counter)(group) },
                None => std::ptr::null(),
            }),
            shut_down: Cell::new(false),
            owner_dropped: Cell::new(false),
            release_gate: ReleaseGate::new(ReleaseGate::growth_from_env()),
            idle_floor: Cell::new(process_footprint().unwrap_or(u64::MAX)),
            member_payloads: RefCell::new(Vec::new()),
            retired_members: RefCell::new(Vec::new()),
            lingering: RefCell::new(Vec::new()),
            deferred_waker: RefCell::new(None),
            cross_origin_proxy_delegate: RefCell::new(None),
            has_popup_proxies: Cell::new(false),
            has_cross_origin_windows: Cell::new(false),
            has_cross_origin_delegate: Cell::new(false),
            collections: crate::interned::Collections::new(),
            coop_on: Cell::new(false),
            coop_flag: Cell::new(std::ptr::null_mut()),
            hook_state: class::HookState::default(),
            held: RefCell::new(crate::persistent::HeldValues::default()),
            coverage_users: Cell::new(0),
            coverage_cursor: Cell::new(0),
            coverage_realms: RefCell::new(None),
            time_zone_set: Cell::new(false),
            bytecode_cache: RefCell::new(crate::bytecode_cache::default()),
            precompiled_from_cache: RefCell::default(),
            agent_values: RefCell::default(),
            realm_addresses: RefCell::default(),
            proof_stack_words: Cell::new(0),
            refusal_detail: RefCell::new(None),
        });
        // Watchdog is armed lazily in `terminate_handle` / `set_interrupt_check`
        // so engines that never request termination avoid a per-entry CPU-time syscall.
        if set_current {
            CURRENT.with(|c| *c.borrow_mut() = Rc::downgrade(&inner));
            callback_tls().terminating.set(false);
        } else {
            DETACHED.with(|list| {
                let mut list = list.borrow_mut();
                list.retain(|w| w.strong_count() > 0);
                list.push(Rc::downgrade(&inner));
            });
        }
        Ok(Engine { inner })
    }

    pub fn capabilities(&self) -> Capabilities {
        self.inner.caps
    }

    /// Installs the embedder's event observer (replaces any previous one).
    pub fn set_hooks(&self, hooks: Option<Rc<dyn EngineHooks>>) {
        *self.inner.hooks.borrow_mut() = hooks;
    }

    /// Registers host class `C` (and its ancestors). Must happen before the
    /// realms that should expose it are created.
    pub fn register<C: class::JsClass>(&self) -> class::ClassId {
        class::register::<C>(&self.inner)
    }

    /// Creates a realm (global object + bound host classes).
    pub fn create_realm(&self, options: RealmOptions) -> Result<Realm, JsError> {
        crate::realm::create(&self.inner, options)
    }

    /// Creates a realm in this thread's live engine, including from an
    /// embedder callback whose owner already borrows the `Engine` handle.
    /// No new engine or class registration occurs. The caller must release
    /// native state borrows before calling: creation can run engine hooks and
    /// allocate/collect JavaScript objects. An absent or dropped owner is an
    /// error, even if old realm handles still keep its heap alive.
    pub fn create_realm_in_current_thread(options: RealmOptions) -> Result<Realm, JsError> {
        let inner = current_inner().ok_or(JsError::ContextDestroyed)?;
        crate::realm::create(&inner, options)
    }

    /// [`Engine::create_realm_in_current_thread`] for a realm made when it
    /// is first entered: its id, name and origin exist now (so it can be
    /// announced and found), its context, interfaces and `setup` are made
    /// by the first [`Realm::scope`], wherever that happens. Disposing it
    /// before then costs nothing.
    pub fn defer_realm_in_current_thread(
        options: RealmOptions,
        setup: crate::realm::DeferredSetup,
    ) -> Result<Realm, JsError> {
        let inner = current_inner().ok_or(JsError::ContextDestroyed)?;
        crate::realm::create_deferred(&inner, options, setup)
    }

    /// Installs a check this thread runs at every watchdog poll (about every
    /// 50 ms) while JavaScript executes; when it returns true the running
    /// script is terminated as by [`TerminateHandle::terminate`]. Lets the
    /// owner of the thread notice external events (a client disconnecting)
    /// without a second thread. It must be cheap and must not call JSC.
    pub fn set_interrupt_check(&self, check: Option<Rc<dyn Fn() -> bool>>) {
        let has_check = check.is_some();
        INTERRUPT_CHECK.with(|c| *c.borrow_mut() = check);
        self.inner.interrupt_check_active.set(has_check);
        self.inner.sync_watchdog();
    }

    /// Thread-safe handle to request termination of running JavaScript.
    pub fn terminate_handle(&self) -> Result<TerminateHandle, JsError> {
        if !self.inner.caps.termination {
            return Err(JsError::Unsupported(&"JSContextGroupSetExecutionTimeLimit"));
        }
        self.inner.terminate_handle_issued.set(true);
        self.inner.sync_watchdog();
        Ok(TerminateHandle(self.inner.terminate.clone()))
    }

    /// Clears a pending termination request (call before running new work).
    pub fn clear_termination(&self) {
        self.inner.terminate.requested.store(false, Ordering::SeqCst);
    }

    /// Releases payloads of wrappers finalized by the GC. Call at safe points
    /// (the event loop does this after each task).
    pub fn drain_finalized(&self) -> usize {
        self.inner.drain_finalized()
    }

    /// Frees what a closed page (or a navigated-away document) left behind,
    /// once there is enough of it ([`ReleaseGate`]): a collection of the
    /// engine's heap, then the allocator's retained free pages are returned
    /// to the OS (`release_memory`). The collection is left to the caller's
    /// next idle moment ([`Engine::release_pending`], then
    /// [`Engine::settle`]): run inside the command that closed the page it
    /// cost that command 5-8 ms, with the closing code on the stack, which
    /// JavaScriptCore scans conservatively, and a compilation still running
    /// keeps its realm too, so the closed page's heap could survive it
    /// (measured: a React app's 30 MB stayed until the next close) and the
    /// idle loop had to collect again anyway; and the allocator's pages it
    /// returned were re-committed by the next page at once. Only a process
    /// grown past the gate's ceiling ([`RELEASE_CEILING_FACTOR`]) collects
    /// at once, or a close past the gate after one that left its collection
    /// waiting with no idle moment since ([`RELEASE_PUT_OFF_CLOSES`]), so
    /// one that never idles is still held. A closed page's
    /// wrappers and DOM are otherwise kept until the next collection, which
    /// an idle test process may never run: every close leaves one pending.
    ///
    /// Measured on 20 open/boot/close cycles of a 2 MB app: the process
    /// plateaus at 270 MB instead of 339 MB. `PYRO_RELEASE_ON_CLOSE=0`
    /// turns it off (benchmark comparison).
    /// How many realms linger now ([`crate::Realm::linger`]): kept until the
    /// collector finds their global object dead.
    pub fn lingering_realms(&self) -> usize {
        self.inner.lingering_count()
    }

    pub fn release_closed(&self) {
        self.release_with_limit(self.inner.release_gate.put_off_limit);
    }

    /// Variant of [`Engine::release_closed`] for top-level document navigations:
    /// allows up to `NAVIGATION_PUT_OFF_LIMIT` closes past the growth gate before
    /// running a synchronous full GC during `commit_document` (still collects
    /// immediately past the ceiling or during idle `settle`).
    pub fn release_navigated(&self) {
        let limit = self.inner.release_gate.put_off_limit.max(NAVIGATION_PUT_OFF_LIMIT);
        self.release_with_limit(limit);
    }

    fn release_with_limit(&self, put_off_limit: u32) {
        if self.inner.release_gate.exiting.get()
            || std::env::var("PYRO_RELEASE_ON_CLOSE").is_ok_and(|v| v == "0")
        {
            return;
        }
        let gate = &self.inner.release_gate;
        let footprint = process_footprint();
        if gate.should_collect(footprint) && gate.collect_due_now_with(footprint, put_off_limit) {
            self.settle();
        } else {
            // The allocator's cheap pass only: the thread's delayed frees
            // and empty pages, no purge of retained memory (the idle
            // `settle` does that), so the page closed just now does not
            // keep its Rust-side pages until then.
            trim_memory();
        }
        gate.pending.set(true);
        gate.code_pending.set(true);
    }

    /// For a process that exits once its pages are closed (a forked
    /// connection's): from now on closes neither collect nor trim, since the
    /// exit returns every page at once and a collection would only copy the
    /// heap's pages it marks (they are shared with the template).
    pub fn skip_release_until_exit(&self) {
        self.inner.release_gate.exiting.set(true);
    }

    /// [`Engine::release_closed`] for a document whose replacement leaves
    /// nothing worth a full collection (a page's first document, its initial
    /// about:blank one): no collection, but the footprint is still a reading
    /// for the gate. Those moments are a process's low points, a test's
    /// first navigation for one, and the gate measures growth from the
    /// lowest reading: without them, the first reading would be a close
    /// with an app loaded, and later closes would rarely collect.
    pub fn note_release_point(&self) {
        if let Some(now) = process_footprint() {
            self.inner.release_gate.observe(now);
        }
    }

    /// [`Engine::release_closed`] for a document that was never loaded but
    /// that scripts may have filled (an initial about:blank one written by
    /// `page.setContent`): usually little to free, sometimes a lot. A reading
    /// for the gate, as [`Engine::note_release_point`] takes, and no
    /// collection now. Only when the gate is due is a collection left
    /// pending, for the next close or an idle moment
    /// ([`Engine::release_pending`]). Collecting at once ran a second full
    /// collection when the page closed soon after (setContent, goto, close:
    /// 8% more instructions), and leaving one pending for a small document
    /// had the idle loop drop the live page's compiled code (`settle_idle`)
    /// after its first quiet second.
    pub fn defer_release_if_due(&self) {
        if std::env::var("PYRO_RELEASE_ON_CLOSE").is_ok_and(|v| v == "0") {
            return self.note_release_point();
        }
        self.inner.release_gate.defer_if_due(process_footprint());
    }

    /// The growth past which a release collects, as
    /// `PYRO_RELEASE_GROWTH` sets it, for this engine (tests).
    #[doc(hidden)]
    pub fn set_release_growth(&self, min_bytes: u64, percent: u64) {
        self.inner.release_gate.set_growth((min_bytes, percent));
    }

    /// The ceiling past which [`Engine::release_closed`] collects at once,
    /// set apart from the gate (tests).
    #[doc(hidden)]
    pub fn set_release_ceiling(&self, min_bytes: u64, percent: u64) {
        self.inner.release_gate.ceiling.set((min_bytes, percent));
    }

    /// How many closes past the gate left their collection waiting since
    /// the last one ran (tests; [`RELEASE_PUT_OFF_CLOSES`]).
    #[doc(hidden)]
    pub fn release_put_off(&self) -> u32 {
        self.inner.release_gate.put_off.get()
    }

    /// Whether a closed page is still waiting for the collection
    /// [`Engine::release_closed`] put off. [`Engine::settle`] runs it.
    pub fn release_pending(&self) -> bool {
        self.inner.release_gate.pending.get()
    }

    /// Whether a closed page's compiled code is still kept
    /// ([`Engine::settle_idle`] drops it). Set with every close, cleared by
    /// `settle_idle` only: a caller keeps the code through short idle
    /// moments (a test suite's gaps) and drops it after a long one.
    pub fn code_release_pending(&self) -> bool {
        self.inner.release_gate.code_pending.get()
    }

    /// A full synchronous collection, finalized wrappers released, free
    /// pages returned to the OS: a page that just finished booting, or a
    /// closed one, costs its live size instead of the heap's growth peak.
    pub fn settle(&self) {
        // Finished compilations only: a page close must not wait for an FTL
        // compile. One still running holds its realm until the next settle.
        self.collect_and_finalize(false);
        release_memory();
        // The collection freed the closed page's blocks to JSC's allocator,
        // whose scavenger returns them to the system only later, if at all
        // while the process stays busy: do it now (patched JSC).
        if let Some(f) = sys::spi::get().release_free_memory {
            unsafe { f(self.inner.group()) };
        }
        self.inner.release_gate.pending.set(false);
        self.inner.release_gate.put_off.set(0);
        self.inner.idle_floor.set(process_footprint().unwrap_or(u64::MAX));
    }

    /// [`Engine::settle`] for a thread that has gone quiet with its pages
    /// still open, when the process grew by [`IDLE_GROWTH`] since this VM
    /// was last settled. Whether it collected.
    ///
    /// JavaScriptCore collects when script allocates, and while collections
    /// follow one another closely it lets the young generation reach 8 heap
    /// steps (32 MB) before the next one. A VM whose script then stops keeps
    /// that garbage, and what the garbage holds outside the heap, for as long
    /// as it stays quiet: the timers that collect an idle VM (JSC's GC
    /// activity callbacks) need a run loop that only the system framework
    /// has.
    ///
    /// This trades CPU for memory. Measured with a 2.7 MB app that a service
    /// worker precaches (17 MB fetched), page open and both threads quiet:
    /// 148 MB footprint instead of 198 MB (JavaScriptCore's allocator holds
    /// 67 MB of objects instead of 108 MB); the page alone, without the
    /// worker, 106 MB instead of 118 MB. The page's collection costs 110 to
    /// 150 M instructions and 23 to 32 ms of CPU, 2 to 4% of what loading
    /// that app costs, at a moment the thread had nothing to do; a command
    /// that arrives during it waits for it. A run whose commands follow one
    /// another never pays it. `PYRO_IDLE_COLLECT=0` turns it off.
    ///
    /// Not in a forked connection's process unless
    /// `PYRO_IDLE_COLLECT=1`: it exits with its connection, so the
    /// memory comes back anyway, and pages that paused there for 2.5 s cost
    /// 1.4% more instructions (for 44 MB less while one is open).
    ///
    /// The alternative, a lower young-generation limit
    /// (`JSC_maxEdenSizeForRateLimitingMultiplier`), gives the same memory
    /// and costs the bursts their speed: a Playwright locator over 2000 rows
    /// took 16% more instructions with the limit at 4 MB, 8% at 8 MB, 3% at
    /// 16 MB.
    pub fn settle_if_grown(&self) -> bool {
        let on = match std::env::var("PYRO_IDLE_COLLECT").as_deref() {
            Ok("0") => false,
            Ok("1") => true,
            _ => !FORK_CHILD.load(Ordering::Relaxed),
        };
        if !on {
            return false;
        }
        let Some(now) = process_footprint() else { return false };
        let floor = self.inner.idle_floor.get();
        if now < floor {
            // Another thread released, or this one did without settling.
            self.inner.idle_floor.set(now);
            return false;
        }
        if now - floor < IDLE_GROWTH.0.max(floor / 100 * IDLE_GROWTH.1) {
            return false;
        }
        self.settle();
        true
    }

    /// A full synchronous collection and what follows from it on the Rust
    /// side: finalized wrappers' payloads dropped, dead realms swept.
    /// `wait_for_jit` waits for running compilations too (each holds its
    /// code's realm until it is installed).
    fn collect_and_finalize(&self, wait_for_jit: bool) {
        self.complete_jit_plans(wait_for_jit);
        self.synchronous_gc();
        class::drain_finalized(&self.inner);
        crate::interned::sweep_realms(&self.inner, true);
        self.inner.release_dead_members();
    }

    /// [`Engine::settle`] for a process that has gone idle: first drops every
    /// compiled and unlinked code (the bytecode cache included; patched JSC),
    /// which a closed page's scripts otherwise keep for a reload that may
    /// never come. The next page re-parses what it loads. Measured after
    /// closing a React app: 69 MB footprint with `settle`, 39 MB with this.
    pub fn settle_idle(&self) {
        if let Some(f) = sys::spi::get().delete_all_code {
            unsafe { f(self.inner.group()) };
        }
        self.settle();
        self.inner.release_gate.code_pending.set(false);
    }

    /// Requests a full garbage collection (asynchronous in JSC).
    pub fn collect_garbage(&self) {
        unsafe { sys::JSGarbageCollect(self.inner.root_ctx()) }
    }

    /// Synchronous full collection when the SPI is available (tests/benchmarks),
    /// after every JIT compilation has finished, so that what it finds depends
    /// on reachability alone.
    pub fn collect_garbage_now(&self) -> bool {
        self.complete_jit_plans(true);
        self.synchronous_gc()
    }

    /// Installs finished JIT compilations (also running ones when `wait`). The
    /// worklist holds a finished plan until the next tier-up check in the VM, and
    /// the GC marks its CodeBlock, which reaches that code's global object: a
    /// helper that tiered up shortly before its page closed keeps the closed realm
    /// alive through every collection in between. No-op on the system framework.
    /// Patch 0040: `wake` is called whenever the VM schedules deferred work (the settling of
    /// `WebAssembly.compile`, `instantiate` and their streaming forms, finished on a compilation
    /// thread), from any thread and with JavaScriptCore locks held: it may only wake this engine's
    /// loop, which then calls [`Engine::run_deferred_work`] between tasks. It is also called once
    /// here, on this thread, for work a recycled engine holds from before. Replaces an earlier
    /// waker. False (and nothing set) on an engine without the patch, whose deferred work only
    /// a WTF run loop would run.
    pub fn set_deferred_work_waker(&self, wake: impl Fn() + Send + Sync + 'static) -> bool {
        let Some(set) = sys::spi::get().set_deferred_work_callback else { return false };
        let waker: Box<DeferredWaker> = Box::new(Box::new(wake));
        let info = &*waker as *const DeferredWaker as *mut std::ffi::c_void;
        // SAFETY: the group is alive and used by this thread; `info` stays valid until the
        // callback is replaced or removed (shutdown), the previous one only after this call.
        unsafe { set(self.inner.group, Some(deferred_work_wake), info) };
        // A recycled engine may hold work scheduled before this waker existed, whose notification
        // went to the previous one: one wake now lets the new loop run it.
        waker();
        *self.inner.deferred_waker.borrow_mut() = Some(waker);
        true
    }

    /// Runs the VM's ready deferred work (promise reactions included), as a task of its own: call
    /// it between tasks with no JavaScript of this thread on the stack. True while work is still
    /// pending; false without patch 0040.
    pub fn run_deferred_work(&self) -> bool {
        match sys::spi::get().run_deferred_work {
            // SAFETY: the group is alive and used by this thread only.
            Some(run) => unsafe { run(self.inner.group) },
            None => false,
        }
    }

    /// Registers the callback that returns a caller-realm cross-origin `WindowProxy`
    /// delegate when a `JSGlobalProxy` is accessed across origins (patch 0057:
    /// `WindowShield` or `document.domain` isolation).
    pub fn set_cross_origin_proxy_delegate(
        &self,
        delegate: impl for<'s> Fn(&Scope<'s>, Object<'s>, &Realm) -> Option<Object<'s>> + 'static,
    ) -> bool {
        let Some(set) = sys::spi::get().set_cross_origin_global_proxy_delegate_callback else {
            return false;
        };
        let boxed: Box<CrossOriginProxyDelegate> = Box::new(Box::new(delegate));
        let info = &*boxed as *const CrossOriginProxyDelegate as *mut std::ffi::c_void;
        unsafe { set(self.inner.group, Some(cross_origin_proxy_delegate_trampoline), info) };
        *self.inner.cross_origin_proxy_delegate.borrow_mut() = Some(boxed);
        self.inner.has_cross_origin_delegate.set(true);
        true
    }
}

impl EngineInner {
    #[inline]
    pub(crate) fn has_popup_proxies(&self) -> bool {
        self.has_popup_proxies.get()
    }

    #[inline]
    pub(crate) fn has_cross_origin_delegate_installed(&self) -> bool {
        self.has_cross_origin_delegate.get()
    }

    #[inline]
    pub(crate) fn has_cross_origin_window_proxies(&self) -> bool {
        self.has_popup_proxies.get() || self.has_cross_origin_windows.get() || self.has_cross_origin_delegate.get()
    }

    pub(crate) fn has_cross_origin_delegate(
        &self,
        scope: &Scope<'_>,
        proxy: Object<'_>,
        target_realm: &Realm,
    ) -> bool {
        if !self.has_cross_origin_delegate.get() {
            return false;
        }
        let borrow = self.cross_origin_proxy_delegate.borrow();
        let Some(cb) = borrow.as_ref() else { return false };
        cb(scope, proxy, target_realm).is_some()
    }
}

impl Engine {

    fn complete_jit_plans(&self, wait: bool) {
        if let Some(f) = sys::spi::get().complete_jit_plans {
            // SAFETY: the group is alive and used by this thread only.
            unsafe { f(self.inner.group, wait) };
        }
    }

    fn synchronous_gc(&self) -> bool {
        match sys::spi::get().synchronous_gc_for_debugging {
            Some(f) => {
                unsafe { f(self.inner.root_ctx()) };
                true
            }
            None => {
                self.collect_garbage();
                false
            }
        }
    }

    /// Informs the GC about native memory owned by JS-reachable objects.
    pub fn report_extra_memory(&self, bytes: usize) {
        if let Some(f) = sys::spi::get().report_extra_memory_cost {
            unsafe { f(self.inner.root_ctx(), bytes) }
        }
    }

    /// Makes a `fork()` of this process safe for JavaScriptCore: finishes a
    /// collection under way (it starts none: [`Engine::settle`] first for a
    /// compact parent) and JIT work, parks every JSC helper thread and holds
    /// its timer thread until [`Engine::did_fork`]. Call on the engine's
    /// thread, outside of script, with no other thread running JavaScript,
    /// right before `fork()`, then [`Engine::did_fork`] in both processes.
    /// The child keeps this engine with all of its state, shared
    /// copy-on-write with the parent.
    pub fn prepare_for_fork(&self) -> Result<(), JsError> {
        let Some((prepare, _, _)) = sys::spi::get().fork() else {
            return Err(JsError::Unsupported(&"fork (patched JavaScriptCore)"));
        };
        self.drain_finalized();
        // SAFETY: the group is alive and used by this thread only.
        if unsafe { prepare(self.inner.group, FORK_PREPARE_TIMEOUT_SECS) } {
            Ok(())
        } else {
            unsafe { (sys::spi::get().fork().expect("checked").1)(false) };
            Err(JsError::Type("JavaScriptCore helper threads did not stop".into()))
        }
    }

    /// Call right after `fork()` in the parent (`child: false`) and in the
    /// child (`child: true`), after a successful [`Engine::prepare_for_fork`].
    /// In the child every realm also gets a new `Math.random()` seed.
    pub fn did_fork(&self, child: bool) {
        let Some((_, did_fork, reseed)) = sys::spi::get().fork() else { return };
        // SAFETY: called on the engine's thread after prepare_for_fork; the
        // contexts are alive (the root always, realms while listed and live).
        unsafe {
            did_fork(child);
            if child {
                FORK_CHILD.store(true, Ordering::Relaxed);
                self.inner.release_gate.forked();
                if std::env::var_os("PYRO_IDLE_COLLECT").is_some_and(|v| v == "1") {
                    self.inner.idle_floor.set(process_footprint().unwrap_or(u64::MAX));
                }
                for (global, realm) in self.inner.realms.borrow().iter() {
                    if realm.upgrade().is_some_and(|r| !r.is_lingering()) {
                        reseed(*global as sys::JSGlobalContextRef);
                    }
                }
            }
        }
    }

    /// Calls `hook` after script adds a property to a wrapper on this thread, by assignment or
    /// `defineProperty`. It must not run JavaScript. Does nothing on unpatched JavaScriptCore.
    pub fn set_wrapper_property_hook(&self, hook: WrapperPropertyHook) {
        WRAPPER_PROPERTY_HOOK.set(Some(hook));
        if let Some(set) = sys::spi::get().set_wrapper_property_added {
            // SAFETY: a process-wide function pointer, to a function that looks up this thread's hook.
            unsafe { set(Some(wrapper_property_added)) };
        }
    }

    /// Sets the time zone of `Date`, `Intl` and `Temporal` in this engine's VM,
    /// which covers all of its realms and no other engine. `None` returns to
    /// the host's zone. `Ok(false)`, changing nothing, for an ID `Intl` does not
    /// know. Needs the patched JavaScriptCore.
    pub fn set_time_zone(&self, id: Option<&str>) -> Result<bool, JsError> {
        let Some(set) = sys::spi::get().set_time_zone else {
            return if id.is_none() {
                Ok(true)
            } else {
                Err(JsError::Unsupported(&"time zone override (patched JavaScriptCore)"))
            };
        };
        let id = match id.map(std::ffi::CString::new) {
            Some(Ok(id)) => Some(id),
            Some(Err(_)) => return Ok(false),
            None => None,
        };
        // SAFETY: the group is alive and used by this thread only; the string
        // is NUL-terminated and read during the call.
        let set = unsafe { set(self.inner.group, id.as_ref().map_or(std::ptr::null(), |id| id.as_ptr())) };
        if set {
            self.inner.time_zone_set.set(id.is_some());
        }
        Ok(set)
    }

    /// What the VM's heap holds now ([`HeapCounts`]); `None` without the
    /// statistics SPI. Walks the heap: not for a hot path.
    pub fn heap_counts(&self) -> Option<HeapCounts> {
        let stats = sys::spi::get().memory_usage_statistics?;
        let root = self.inner.root_ctx();
        // SAFETY: the root context is alive and used by this thread only. The
        // object is a plain one made in the root context, whose properties
        // are data properties: reading them runs no script.
        unsafe {
            let object = stats(root);
            if object.is_null() {
                return None;
            }
            let read = |name: &str| -> Option<u64> {
                let name = crate::string::JsString::new(name);
                let mut exc = std::ptr::null();
                let value = sys::JSObjectGetProperty(root, object, name.as_raw(), &mut exc);
                if !exc.is_null() || value.is_null() {
                    return None;
                }
                let number = sys::JSValueToNumber(root, value, &mut exc);
                (exc.is_null() && number.is_finite() && number >= 0.0).then_some(number as u64)
            };
            // Cells alive by class name; a class without one is absent.
            let types = {
                let name = crate::string::JsString::new("objectTypeCounts");
                let mut exc = std::ptr::null();
                let value = sys::JSObjectGetProperty(root, object, name.as_raw(), &mut exc);
                if !exc.is_null() || value.is_null() || !sys::JSValueIsObject(root, value) {
                    return None;
                }
                sys::JSValueToObject(root, value, &mut exc)
            };
            if types.is_null() {
                return None;
            }
            let alive = |class: &str| -> Option<u64> {
                let name = crate::string::JsString::new(class);
                let mut exc = std::ptr::null();
                let value = sys::JSObjectGetProperty(root, types, name.as_raw(), &mut exc);
                if !exc.is_null() || value.is_null() {
                    return None;
                }
                if sys::JSValueIsUndefined(root, value) {
                    return Some(0);
                }
                let number = sys::JSValueToNumber(root, value, &mut exc);
                (exc.is_null() && number.is_finite() && number >= 0.0).then_some(number as u64)
            };
            Some(HeapCounts {
                heap_size: read("heapSize")?,
                protected: read("protectedObjectCount")?,
                globals: read("globalObjectCount")?,
                protected_globals: read("protectedGlobalObjectCount")?,
                cached_code: alive("UnlinkedProgramCodeBlock")?
                    + alive("UnlinkedEvalCodeBlock")?
                    + alive("UnlinkedModuleProgramCodeBlock")?,
            })
        }
    }

    /// JavaScriptCore's account of this VM's heap as JSON (a diagnostic):
    /// `heapSize` (live cells and their out-of-line storage, plus
    /// `extraMemorySize`), `heapCapacity` (the blocks that hold them, plus
    /// `extraMemorySize`), `extraMemorySize` (what cells reported they own
    /// outside the heap: string characters, array buffers, compiled code),
    /// `objectCount` and `objectTypeCounts` (cells by class). Walks the
    /// heap; `None` on the system framework.
    pub fn memory_statistics_json(&self) -> Option<String> {
        let stats = sys::spi::get().memory_usage_statistics?;
        let root = self.inner.root_ctx();
        // SAFETY: the root context is alive and used by this thread only. The
        // object is a plain one made in the root context with data properties
        // only (numbers, and one plain object of numbers): serialising it runs
        // no script.
        unsafe {
            let object = stats(root);
            if object.is_null() {
                return None;
            }
            let mut exc = std::ptr::null();
            let json = sys::JSValueCreateJSONString(root, object as sys::JSValueRef, 0, &mut exc);
            if !exc.is_null() || json.is_null() {
                return None;
            }
            Some(crate::string::JsString::from_raw_owned(json).to_string())
        }
    }

    /// How many words of this thread's stack, from the proof's frame to the stack's base, named a realm of
    /// this engine that was already disposed when the last [`Engine::recycle`] ran its collections. A
    /// conservative collector treats each as a reference, so one makes the proof refuse
    /// ("a global object survived"): the stack of the thread that proves must hold none.
    pub fn last_proof_stack_words(&self) -> usize {
        self.inner.proof_stack_words.get()
    }

    /// Where the words behind the last refusal of [`Engine::recycle`] are: how many, and the functions
    /// whose frames hold them. Taken: a second call gives `None` until the next refusal.
    pub fn take_refusal_detail(&self) -> Option<String> {
        self.inner.refusal_detail.borrow_mut().take()
    }

    /// Whether nothing has used this engine since it was made (or since
    /// [`Engine::recycle`] last succeeded): no realm was created in it and
    /// its time zone is the host's. Class registration does not count.
    pub fn untouched(&self) -> bool {
        self.inner.next_realm_id.get() == 1 && !self.inner.time_zone_set.get()
    }

    /// Returns the engine to the state [`Engine::new`] plus class
    /// registration left it in, for an owner that is done with it and wants
    /// to hand it to an unrelated one, or says why it cannot be proven to be
    /// in that state. An engine that refuses must be dropped.
    ///
    /// Call on the engine's thread, outside of script, after every realm was
    /// disposed and every handle dropped. `clean` is what
    /// [`Engine::heap_counts`] read on an engine built the same way that
    /// nothing had used yet.
    ///
    /// What makes the proof, for an engine something used:
    /// - no `Realm`, `Persistent` or payload still refers to the engine;
    /// - no script was ever terminated in it (JavaScriptCore keeps the
    ///   termination pending in places this code cannot see);
    /// - coverage is off and no module was precompiled into the VM;
    /// - after a full synchronous collection, the VM holds exactly one
    ///   global object, the engine's own root, which no script ever ran in.
    ///   Every other JavaScript object reaches its realm's global object
    ///   through its structure, and so does a queued microtask, a pending
    ///   promise reaction, a module record, a timer's callback or a piece
    ///   of code linked to a realm: with no second global object alive,
    ///   none of them is;
    /// - it protects exactly the values a clean engine protects, plus one
    ///   per top-level code block left alive in its unlinked form
    ///   ([`HeapCounts::cached_code`]). With no realm alive only the VM's
    ///   source-keyed code cache refers to those, with one strong handle
    ///   for each, so the count leaves no room for a handle to anything
    ///   else. (A balance of two counts, not the cache's own count, which
    ///   JavaScriptCore does not report: a code block kept alive by a stale
    ///   word on the stack instead of the cache would make room for one
    ///   handle. Only one to a value that refers to no global object could
    ///   use it: a string, a symbol, a number. Every object keeps its
    ///   global object alive and fails the count above.);
    /// - the live heap is no more than [`RECYCLE_HEAP_SLACK`] above the
    ///   clean engine's.
    ///
    /// An engine that fails the last two (the cache also holds what a
    /// `Function` constructor compiled, which the count cannot tell from a
    /// handle of somebody's; a large application's code is above the
    /// bound) has every compiled and cached code deleted and is collected
    /// and compared once more: it must then protect exactly what a clean
    /// engine does.
    ///
    /// What survives is VM-wide and carries no script-visible state: the
    /// atom table, the structures of the root context, the classes, and the
    /// code cache with JavaScriptCore's own builtins in their unlinked form:
    /// source text and the bytecode made from it, which refer to no realm
    /// and no object of one. The next owner's realm does not parse the
    /// builtins again, nor a script whose text and URL the last owner also
    /// ran; that it starts faster for it is all it can learn. An owner that
    /// does not come soon finds no code either
    /// ([`Engine::settle_idle`]).
    pub fn recycle(&self, clean: Option<HeapCounts>) -> Result<(), &'static str> {
        // The collector scans this thread's stack conservatively, and the frames of the proof
        // (this function's callees down to the collector's entry) are made over the memory the
        // closed pages' calls left words in: a pointer into a dead realm in a slot no frame has
        // written since keeps its global alive ("a global object survived"). JavaScriptCore
        // sanitizes the stack below its own entry only, so the memory the proof's Rust frames
        // use is overwritten first, and `recycle_proof` is called after it.
        clear_dead_stack();
        self.recycle_proof(clean)
    }

    #[inline(never)]
    fn recycle_proof(&self, clean: Option<HeapCounts>) -> Result<(), &'static str> {
        let inner = &self.inner;
        // (What an earlier proof found says nothing about this one.)
        inner.refusal_detail.borrow_mut().take();
        inner.proof_stack_words.set(0);
        let tls = callback_tls();
        if inner.is_shut_down() || !inner.is_current() {
            return Err("not this thread's live engine");
        }
        if tls.depth.get() > 0 || !tls.entry.get().is_null() {
            return Err("JavaScript is running");
        }
        if inner.terminate.ever.load(Ordering::SeqCst)
            || inner.terminate.requested.load(Ordering::SeqCst)
            || tls.terminating.get()
        {
            return Err("a script was terminated");
        }
        if inner.coverage_users.get() > 0 {
            return Err("coverage is on");
        }
        if Self::has_module_precompile() && self.module_precompile_stats().modules > 0 {
            return Err("modules were precompiled");
        }
        *inner.hooks.borrow_mut() = None;
        INTERRUPT_CHECK.with(|c| *c.borrow_mut() = None);
        inner.interrupt_check_active.set(false);
        inner.sync_watchdog();
        if self.untouched() {
            if Rc::strong_count(inner) != 1 {
                return Err("a handle still refers to the engine");
            }
            return Ok(());
        }
        // Handles and realms a wrapper's payload holds go with the payload,
        // in the collection below: they are counted after it.
        let clean = clean.ok_or("no clean heap to compare with")?;
        // The agent's shared values ([`crate::Scope::agent_value`]) are the
        // last owner's: the next one makes its own on first use.
        inner.agent_values.borrow_mut().clear();
        if inner.time_zone_set.get() && !self.set_time_zone(None).unwrap_or(false) {
            return Err("the time zone override stays");
        }
        // Memory is not returned to the system here: the next owner may
        // come at once, and one that does not leaves time for `settle_idle`.
        //
        // With the code kept first; an engine that cannot be proven clean
        // that way (a `Function` constructor's source in the cache, more
        // code than the heap bound allows) is tried once more as an engine
        // without any code.
        if self.prove_clean(clean, false).is_err() {
            self.prove_clean(clean, true)?;
        }
        if Rc::strong_count(inner) != 1 {
            return Err("a handle still refers to the engine");
        }
        inner.next_realm_id.set(1);
        inner.realm_addresses.borrow_mut().clear();
        inner.coverage_cursor.set(0);
        inner.release_gate.forked();
        Ok(())
    }

    /// One attempt at [`Engine::recycle`]'s proof: collects, after deleting
    /// every compiled and cached code when `delete_code`, and compares what
    /// is left with `clean`.
    fn prove_clean(&self, clean: HeapCounts, delete_code: bool) -> Result<(), &'static str> {
        let inner = &self.inner;
        // A payload freed by the first collection may have held the last
        // handle of another object: collect until nothing more is freed.
        let mut counts = None;
        for _ in 0..3 {
            if delete_code {
                if let Some(f) = sys::spi::get().delete_all_code {
                    // SAFETY: the group is alive and used by this thread only.
                    unsafe { f(inner.group()) };
                }
            }
            // Patch 0040: the VM's deferred work (DeferredWorkTimer, which an embedder runs: some
            // of it queued for the closed pages, some by the collections here) runs before each
            // collection, as JavaScriptCore's own run loop would run it. Left queued, a closed
            // page's global stayed alive (measured: one extra global on every recycled engine's
            // second client; doWork also ends the VM's synchronous execution, which lets go of
            // what weak reads kept for it), and the engine was never proven clean again.
            self.run_deferred_work();
            self.collect_and_finalize(true);
            counts = self.heap_counts();
            if inner.pending_finalizers() == 0 && counts.is_some_and(|c| c.globals <= clean.globals) {
                break;
            }
        }
        // (And what the last collection queued: the next client's loop is only woken for work
        // scheduled once this has run, JavaScriptCore keeping its timer set till then.)
        self.run_deferred_work();
        let counts = counts.ok_or("no heap statistics")?;
        // The stack as the collector saw it (this frame and every caller's): a word that names a realm
        // gone since is a stale copy that kept its global object alive, never a reference of the
        // engine's (those are counted below).
        let stack_words = scan_stack_for(stack_pointer(), &inner.realm_addresses.borrow());
        inner.proof_stack_words.set(stack_words.len());
        if inner.pending_finalizers() != 0 {
            return Err("finalizers still pending");
        }
        if counts.globals != clean.globals || counts.protected_globals != clean.protected_globals {
            *inner.refusal_detail.borrow_mut() = Some(describe_stack_words(&stack_words));
            return Err("a global object survived");
        }
        if !inner.realms.borrow().is_empty() || !inner.retired_members.borrow().is_empty() {
            return Err("a realm's state survived");
        }
        if !inner.held.borrow_mut().reset(inner.root_ctx()) {
            return Err("a held value survived");
        }
        // What a clean engine protects and, with the code kept, the code
        // cache's handles: one per top-level code block alive.
        let expected = |c: &HeapCounts| {
            clean.protected + if delete_code { 0 } else { c.cached_code.saturating_sub(clean.cached_code) }
        };
        // The array of held values was protected; the count is read again
        // only when it was there.
        let counts = if counts.protected == expected(&counts) { counts } else { self.heap_counts().unwrap_or(counts) };
        if counts.protected != expected(&counts) {
            return Err("a protected value survived");
        }
        if counts.heap_size > clean.heap_size + RECYCLE_HEAP_SLACK {
            return Err("the heap stayed above its bound");
        }
        Ok(())
    }

    /// Whether this JavaScriptCore precompiles modules (patch 0027).
    pub fn has_module_precompile() -> bool {
        // SAFETY: plain capability probe without arguments.
        unsafe { sys::modules::pyro_jsc_module_precompile_available() == 1 }
    }

    /// Parses and compiles, ahead of any load, the module that a fetch of
    /// `url` answered with `source` gives a realm ([`crate::ModuleRequest::resolve`]),
    /// with the code of every function in it when `functions`, and keeps it
    /// for the engine's lifetime. A realm of this engine that later loads the
    /// same text from `url`, here or in a process forked from this one,
    /// parses and compiles nothing for it; a load of another text is not
    /// affected. Nothing of the module runs. `false`, keeping nothing, for a
    /// source that is no module (a syntax error), and without the patched
    /// JavaScriptCore.
    pub fn precompile_module(&self, source: &str, url: &str, functions: bool) -> bool {
        if !Self::has_module_precompile() {
            return false;
        }
        if !functions && self.precompile_cached_module(source, url) {
            return true;
        }
        let text = crate::realm::module_source_with_url(source, url);
        // SAFETY: the root context is alive and used by this thread only; the
        // slices outlive the call, which copies them.
        unsafe {
            sys::modules::pyro_jsc_module_precompile(
                self.inner.root,
                text.as_ptr().cast(),
                text.len(),
                url.as_ptr().cast(),
                url.len(),
                std::os::raw::c_int::from(functions),
            ) == 1
        }
    }

    /// [`Engine::precompile_module`] through the bytecode cache: the module's
    /// record and top-level code come from its entry (written first if there
    /// is none), and its functions are decoded from the entry's mapping at
    /// their first call, in the process that calls. `false` when the cache
    /// does not handle the module: it is then precompiled from its source.
    fn precompile_cached_module(&self, source: &str, url: &str) -> bool {
        use crate::bytecode_cache::{CachedSource, Find, SourceKind};
        let prefix = crate::realm::module_prefix(url);
        let Some(cache) = self.inner.bytecode_cache_for(prefix.len() + source.len()) else { return false };
        let (key, entry) = match cache.find(SourceKind::Module, url, &[&prefix, source]) {
            Find::Skip => return false,
            Find::Hit(key, entry) => (key, entry),
            Find::Miss(key) => {
                let text = prefix + source;
                match cache.write_now(self.inner.root, key, SourceKind::Module, url, text) {
                    Some(entry) => (key, entry),
                    None => return false,
                }
            }
        };
        let url = crate::JsString::new(url);
        let cached = CachedSource::new(&entry, true);
        // SAFETY: the root context is alive and used by this thread only;
        // `cached` is given to this one call, which releases its text.
        let kept = unsafe { (cache.spi().precompile)(self.inner.root, &cached.raw, url.as_raw()) };
        if kept {
            self.inner.precompiled_from_cache.borrow_mut().insert(key);
        }
        kept
    }

    /// Sets the bytecode cache this engine's scripts and modules go through
    /// (`None`: none). A new engine uses [`crate::bytecode_cache::default`].
    pub fn set_bytecode_cache(&self, cache: Option<Arc<crate::BytecodeCache>>) {
        *self.inner.bytecode_cache.borrow_mut() = cache;
    }

    /// The engine's bytecode cache.
    pub fn bytecode_cache(&self) -> Option<Arc<crate::BytecodeCache>> {
        self.inner.bytecode_cache.borrow().clone()
    }

    /// What JavaScriptCore did with the cached sources given to this engine:
    /// all zero without the patched JavaScriptCore. A forked process starts
    /// from its parent's values.
    pub fn bytecode_cache_stats(&self) -> BytecodeCacheStats {
        let mut stats = BytecodeCacheStats::default();
        if let Some(spi) = sys::spi::get().bytecode_cache() {
            // SAFETY: the group is alive and used by this thread only.
            unsafe { (spi.stats)(self.inner.group, &mut stats) };
        }
        stats
    }

    /// What [`Engine::precompile_module`] keeps and how loads have used it.
    pub fn module_precompile_stats(&self) -> ModulePrecompileStats {
        let mut stats = ModulePrecompileStats::default();
        // SAFETY: the group is alive and used by this thread only.
        unsafe { sys::modules::pyro_jsc_module_precompile_stats(self.inner.group, &mut stats) };
        stats
    }

    /// Whether this JavaScriptCore has block coverage (patch 0019).
    pub fn has_coverage() -> bool {
        sys::spi::get().coverage().is_some()
    }

    /// Turns block coverage on (counted: on while enables outnumber
    /// disables) or off. The first enable and the last disable drop all
    /// compiled code, which recompiles with or without per-block counters;
    /// with no enable, code runs as it does without this. Takes effect once
    /// no JavaScript runs. The last disable forgets what was counted.
    pub fn set_coverage(&self, enabled: bool) -> Result<(), JsError> {
        let Some((set, _, _)) = sys::spi::get().coverage() else {
            return Err(JsError::Unsupported(&"block coverage (patched JavaScriptCore)"));
        };
        let users = self.inner.coverage_users.get();
        if !enabled && users == 0 {
            return Ok(());
        }
        let users = if enabled { users + 1 } else { users - 1 };
        self.inner.coverage_users.set(users);
        if users == 0 {
            *self.inner.coverage_realms.borrow_mut() = None;
        } else if users == 1 && enabled {
            let live = self.inner.live_realms().iter().map(|r| (r.ctx.get() as usize, r.id)).collect();
            *self.inner.coverage_realms.borrow_mut() = Some(live);
            self.inner.coverage_cursor.set(0);
        }
        // SAFETY: the group is alive and used by this thread only.
        unsafe { set(self.inner.group, enabled) };
        Ok(())
    }

    /// Whether [`Engine::set_coverage`] has it on.
    pub fn coverage_enabled(&self) -> bool {
        self.inner.coverage_users.get() > 0
    }

    /// The scripts first compiled since the last call (or since coverage was
    /// turned on), with their text, in that order.
    pub fn new_scripts(&self) -> Vec<ScriptCoverage> {
        let Some((_, new_sources, _)) = sys::spi::get().coverage() else { return Vec::new() };
        if self.inner.coverage_users.get() == 0 {
            return Vec::new();
        }
        let mut cursor = self.inner.coverage_cursor.get();
        let mut data = (Vec::new(), self.inner.coverage_realms.borrow().clone());
        // SAFETY: the group is alive and used by this thread only;
        // `collect_coverage` only touches `data`, which outlives the call.
        unsafe { new_sources(self.inner.group, &mut cursor, collect_coverage, &mut data as *mut _ as *mut c_void) };
        self.inner.coverage_cursor.set(cursor);
        data.0
    }

    /// What ran since coverage was turned on, per script that has code
    /// compiled since then (without text). Empty when coverage is off. Must
    /// not be called while JavaScript runs.
    pub fn take_coverage(&self) -> Vec<ScriptCoverage> {
        let Some((_, _, take)) = sys::spi::get().coverage() else { return Vec::new() };
        if self.inner.coverage_users.get() == 0 {
            return Vec::new();
        }
        let mut data = (Vec::new(), self.inner.coverage_realms.borrow().clone());
        // SAFETY: as in `new_scripts`.
        unsafe { take(self.inner.group, collect_coverage, &mut data as *mut _ as *mut c_void) };
        data.0
    }

    /// Live realms of this engine.
    pub fn realms(&self) -> Vec<Realm> {
        self.inner.live_realms().into_iter().map(|inner| Realm { inner }).collect()
    }
}

type CoverageData = (Vec<ScriptCoverage>, Option<rustc_hash::FxHashMap<usize, RealmId>>);

/// `JSCoverageSourceCallback` of [`Engine::new_scripts`] and
/// [`Engine::take_coverage`]: `data` is a [`CoverageData`].
unsafe extern "C" fn collect_coverage(
    data: *mut c_void,
    source: *const sys::spi::JSCoverageSource,
    blocks: *const sys::spi::JSCoverageBlock,
    block_count: usize,
    functions: *const sys::spi::JSCoverageFunction,
    function_count: usize,
) {
    // SAFETY: `data` is the caller's `CoverageData`, borrowed for the call;
    // the source, strings and arrays are valid for this call.
    unsafe {
        let (out, realms) = &mut *(data as *mut CoverageData);
        let source = &*source;
        let text = |s: sys::JSStringRef| if s.is_null() { String::new() } else { crate::string::to_rust_string(s) };
        let blocks = if block_count == 0 { &[][..] } else { std::slice::from_raw_parts(blocks, block_count) };
        let functions =
            if function_count == 0 { &[][..] } else { std::slice::from_raw_parts(functions, function_count) };
        out.push(ScriptCoverage {
            source_id: source.source_id,
            realm: realms.as_ref().and_then(|r| r.get(&(source.global as usize)).copied()),
            url: text(source.url),
            origin_url: text(source.origin_url),
            is_module: source.is_module,
            source: text(source.source),
            blocks: blocks.iter().map(|b| (b.start, b.end, b.count)).collect(),
            functions: functions
                .iter()
                .map(|f| FunctionCoverage { start: f.start, end: f.end, executed: f.executed, name: text(f.name) })
                .collect(),
        });
    }
}

/// How long [`Engine::prepare_for_fork`] waits for JSC's helper threads.
const FORK_PREPARE_TIMEOUT_SECS: f64 = 5.0;

/// How often running JavaScript polls the termination flag.
const WATCHDOG_INTERVAL_SECS: f64 = 0.05;

/// Sets process-wide JavaScriptCore options that must be in place before JSC
/// initializes (it reads `JSC_*` environment variables once, at the first VM
/// creation). `Engine::new` calls this; executables should call it at the
/// start of `main`, before spawning threads, since it may set an environment
/// variable. Has no effect if JSC was already initialized in this process.
///
/// `JSC_usePollingTraps=true` (unless the variable is already set): with the
/// JIT enabled (the `com.apple.security.cs.allow-jit` entitlement), JSC's
/// default signal-based traps never deliver the watchdog to JIT-compiled
/// loops, so termination and `JSContextGroupSetExecutionTimeLimit` would not
/// fire; polling traps check in generated code instead.
///
/// `JSC_heapGrowthMaxIncrease=1` (unless the variable is already set): on a
/// machine with at least 16 GB, JSC otherwise lets the heap reach about 4x its
/// live size before the next collection. 1 makes that about 2x, which lowers
/// the peak on pages with a large heap for a few percent more CPU on them. See
/// docs/ARCHITECTURE.md for the measured trade-off.
///
/// `JSC_smallHeapSize=4194304`: the C API makes its VM with JSC's small-heap
/// setting, a collection after every megabyte allocated. A script that
/// allocates steadily (Playwright's selector engine builds arrays of every
/// element it visits) spent 20% of its time collecting. 4 MB between
/// collections takes 19% off such a query (8 MB only 2% more), which is the
/// difference between trailing Chrome on a locator and matching it; it costs
/// memory while script runs, about 14 MB of `ps` RSS on a loaded mid-size SPA.
/// `JSC_smallHeapSize=1048576` in the environment restores the old trade.
///
/// `JSC_sampleInterval=10000`: the period (microseconds) of JavaScriptCore's sampling profiler, which only the JS
/// Self-Profiling API starts (`Scope::sampling_profiler_enable`). 10 ms is the finest `Profiler` sampleInterval
/// Chrome gives, and the profiler's thread (which stays after its first use, paused) wakes a hundred times a second
/// instead of a thousand.
pub fn configure_process() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        for (name, value) in
            [
                ("JSC_usePollingTraps", "true"),
                ("JSC_heapGrowthMaxIncrease", "1"),
                ("JSC_smallHeapSize", "4194304"),
                ("JSC_sampleInterval", "10000"),
                ("JSC_useSharedArrayBuffer", "true"),
            ]
        {
            if std::env::var_os(name).is_none() {
                std::env::set_var(name, value);
                PROCESS_DEFAULTS.lock().unwrap_or_else(|e| e.into_inner()).push(name);
            }
        }
        // The pinned typed loader identifies text imports separately from
        // JavaScript. Enable JSC's import-attribute parser for that type.
        // The untyped system loader cannot make this distinction.
        if unsafe { sys::modules::pyro_jsc_typed_modules_available() } == 1
            && std::env::var_os("JSC_useImportText").is_none()
        {
            std::env::set_var("JSC_useImportText", "true");
            PROCESS_DEFAULTS.lock().unwrap_or_else(|e| e.into_inner()).push("JSC_useImportText");
        }
        // Freed pages leave the resident set (patched JSC): macOS keeps
        // `madvise`d pages resident until it needs them, so a process that
        // closed a page kept reporting its memory as in use.
        // `PYRO_DECOMMIT=madvise` keeps the stock behaviour.
        if std::env::var("PYRO_DECOMMIT").map_or(true, |v| v != "madvise") {
            if let Some(f) = sys::spi::get().set_decommit_replaces_pages {
                unsafe { f(true) };
            }
        }
    });
}

/// The variables [`configure_process`] set itself (the environment had none).
static PROCESS_DEFAULTS: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());

/// Whether [`configure_process`] set environment variable `name` itself (the
/// user did not): a process spawned for another role may replace it with its
/// own default (`serve --fork`'s template does).
pub fn is_process_default(name: &str) -> bool {
    PROCESS_DEFAULTS.lock().unwrap_or_else(|e| e.into_inner()).contains(&name)
}

/// Complete Foundation number initialization in the parent before its first
/// fork, preferably on the main thread before starting VM/network workers.
/// macOS DNS can use these classes lazily through Network/Security entitlement
/// checks; initializing them for the first time in a fork child aborts. Derived
/// templates inherit the completed initialization, including this once guard.
pub fn prepare_process_for_fork() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // SAFETY: the ObjC shim owns its autorelease pool, returns no pointers,
        // and only touches Foundation's thread-safe immutable number classes.
        #[cfg(target_os = "macos")]
        {
            let valid = unsafe { sys::foundation::pyro_foundation_initialize_numbers() };
            assert_eq!(valid, 1, "Foundation number initialization failed before fork");
        }
        // Mach ports do not survive a fork, so in a child JSC's exception port is
        // gone, and a thread entering a VM there (a dedicated worker) crashes
        // registering with it. Signal handlers are inherited. JSC reads this when
        // it initializes, at the first VM, which this function must precede.
        if std::env::var_os("JSC_useMachForExceptions").is_none() {
            std::env::set_var("JSC_useMachForExceptions", "false");
        }
    });
}

/// Builds JavaScriptCore's table of time zones on a thread of its own, which
/// the first `Intl` or `Temporal` use of a zone in a process otherwise does
/// (2.2 ms; patched JSC, where creating a VM no longer does). For a process
/// that forks its pages: built once here, beside engine creation, no page
/// builds it again. Call after [`prepare_process_for_fork`] and with the
/// `JSC_*` environment final (this may be what initializes JavaScriptCore);
/// join the thread before any `fork`. `None`: nothing to build, or no thread.
pub fn prepare_time_zones() -> Option<std::thread::JoinHandle<()>> {
    let build = sys::spi::get().prepare_time_zones?;
    configure_process();
    // SAFETY: the entry point takes no argument, initializes JavaScriptCore
    // itself and builds the table under a `std::call_once`.
    std::thread::Builder::new().name("pyro-time-zones".into()).spawn(move || unsafe { build() }).ok()
}

pub(crate) struct TerminateState {
    requested: AtomicBool,
    /// A termination was ever requested or carried out in this engine
    /// ([`Engine::recycle`] refuses it then).
    ever: AtomicBool,
}

/// The live counts of a VM's heap ([`Engine::heap_counts`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeapCounts {
    /// Bytes of live objects.
    pub heap_size: u64,
    /// Objects protected from collection by a handle (`JSValueProtect`,
    /// a strong handle).
    pub protected: u64,
    /// Global objects alive: the engine's root and one per realm.
    pub globals: u64,
    pub protected_globals: u64,
    /// Top-level code blocks alive in their unlinked form (programs,
    /// indirect evals, modules): bytecode without a realm. Once no realm's
    /// global object is alive, these are the entries of the VM's
    /// source-keyed code cache, which protects each with a strong handle.
    pub cached_code: u64,
}

/// How far above a clean engine's live heap [`Engine::recycle`] accepts.
pub const RECYCLE_HEAP_SLACK: u64 = 1 << 20;

/// `Send + Sync` handle that makes the engine abort running JavaScript at its
/// next watchdog poll (≤ ~50 ms). The aborted call returns
/// `JsError::Terminated`.
///
/// The C API cannot propagate JSC's uncatchable termination through native
/// frames: when a native callback sees termination it rethrows and re-arms the
/// watchdog, so page code that catches it is terminated again within one
/// polling interval.
#[derive(Clone)]
pub struct TerminateHandle(Arc<TerminateState>);

impl TerminateHandle {
    pub fn terminate(&self) {
        self.0.ever.store(true, Ordering::SeqCst);
        self.0.requested.store(true, Ordering::SeqCst);
    }
}

impl EngineInner {
    fn sync_watchdog(&self) {
        if !self.caps.termination || self.is_shut_down() {
            return;
        }
        let want = self.interrupt_check_active.get() || self.terminate_handle_issued.get();
        if want == self.watchdog_armed.get() {
            return;
        }
        if want {
            arm_watchdog(self.group, &self.terminate);
        } else if let Some(clear) = sys::spi::get().clear_execution_time_limit {
            unsafe { clear(self.group) };
        }
        self.watchdog_armed.set(want);
    }
}

fn arm_watchdog(group: sys::JSContextGroupRef, state: &Arc<TerminateState>) {
    if let Some(set) = sys::spi::get().set_execution_time_limit {
        // SAFETY: the Arc pointer stays valid: EngineInner owns a clone and
        // clears the limit before releasing the group.
        unsafe { set(group, WATCHDOG_INTERVAL_SECS, Some(should_terminate), Arc::as_ptr(state) as *mut c_void) };
    }
}

/// Suspends the execution time limit while the engine runs its own setup
/// code (no page script), restoring it on drop. With the limit armed, every
/// VM entry reads the thread's CPU time (a system call); realm creation
/// makes hundreds of entries. Only at depth 0: with page JavaScript on the
/// stack the watchdog keeps running. A termination requested meanwhile is
/// seen at the first poll after the limit is restored.
pub(crate) struct WatchdogPause<'a>(Option<&'a EngineInner>);

impl<'a> WatchdogPause<'a> {
    pub(crate) fn new(engine: &'a EngineInner) -> Self {
        let spi = sys::spi::get();
        if !engine.watchdog_armed.get() || callback_tls().depth.get() > 0 || spi.set_execution_time_limit.is_none() {
            return WatchdogPause(None);
        }
        let Some(clear) = spi.clear_execution_time_limit else { return WatchdogPause(None) };
        // SAFETY: valid group owned by the engine.
        unsafe { clear(engine.group) };
        WatchdogPause(Some(engine))
    }
}

impl Drop for WatchdogPause<'_> {
    fn drop(&mut self) {
        if let Some(engine) = self.0 {
            if engine.watchdog_armed.get() {
                arm_watchdog(engine.group, &engine.terminate);
            }
        }
    }
}

/// Called when native code observed a termination while JS is still on the
/// stack: request it again and restart the watchdog timer for this entry.
pub(crate) fn rearm_termination(ctx: sys::JSContextRef) {
    if let Some(engine) = current_inner() {
        engine.terminate.requested.store(true, Ordering::SeqCst);
        let _ = ctx;
        arm_watchdog(engine.group, &engine.terminate);
    }
}

/// Resets termination state once control is back in Rust (depth 0): clears
/// the request and flushes JSC's pending termination, which otherwise aborts
/// the next entry when page code caught the termination exception.
pub(crate) fn finish_termination(ctx: sys::JSContextRef) {
    callback_tls().terminating.set(false);
    if let Some(engine) = current_inner() {
        engine.terminate.requested.store(false, Ordering::SeqCst);
    }
    let src = crate::string::JsString::new("0");
    let mut exc = std::ptr::null();
    // SAFETY: live context of this thread's engine.
    unsafe { sys::JSEvaluateScript(ctx, src.as_raw(), std::ptr::null_mut(), std::ptr::null(), 1, &mut exc) };
}

unsafe extern "C" fn should_terminate(ctx: sys::JSContextRef, data: *mut c_void) -> bool {
    // SAFETY: data is the TerminateState kept alive by EngineInner. This runs
    // on the thread executing JavaScript (the engine thread).
    let state = unsafe { &*(data as *const TerminateState) };
    let check = INTERRUPT_CHECK.try_with(|c| c.borrow().clone()).ok().flatten();
    if check.is_some_and(|check| check()) {
        state.requested.store(true, Ordering::SeqCst);
    }
    if state.requested.swap(false, Ordering::SeqCst) {
        state.ever.store(true, Ordering::SeqCst);
        callback_tls().terminating.set(true);
        TERMINATIONS.with(|n| n.set(n.get().wrapping_add(1)));
        return true;
    }
    // JSC does not re-arm the limit after the callback declines; re-arming
    // from inside the callback is the pattern WebKit's own API tests use.
    if let Some(set) = sys::spi::get().set_execution_time_limit {
        unsafe { set(sys::JSContextGetGroup(ctx), WATCHDOG_INTERVAL_SECS, Some(should_terminate), data) };
    }
    false
}

/// What returns the process allocator's free pages when it is not the
/// system's ([`set_allocator_release`]).
static ALLOCATOR_RELEASE: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

/// Registers how the executable's global allocator returns its free pages
/// to the operating system: [`release_memory`] calls it besides the system
/// allocator's own release. An executable that replaces the allocator sets
/// it at the start of `main`.
pub fn set_allocator_release(release: fn()) {
    let _ = ALLOCATOR_RELEASE.set(release);
}

/// What frees the process allocator's empty pages without purging its
/// retained memory ([`set_allocator_trim`]).
static ALLOCATOR_TRIM: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

/// Registers the executable's global allocator's cheap collection
/// (mimalloc's `mi_collect(false)`): what [`Engine::release_closed`] runs
/// when it leaves the full release to an idle moment.
pub fn set_allocator_trim(trim: fn()) {
    let _ = ALLOCATOR_TRIM.set(trim);
}

/// The allocator's cheap collection, if the executable registered one.
fn trim_memory() {
    if let Some(trim) = ALLOCATOR_TRIM.get() {
        trim();
    }
}

/// For a thread whose engine is gone (a worker's, about to exit): returns
/// what the engine's heap and the thread's Rust heap left free to the
/// operating system. Nobody else does: the thread that started the worker
/// releases on its own closes, and JavaScriptCore's scavenger may not run
/// again in an idle process.
pub fn release_thread_memory() {
    release_memory();
    if let Some(f) = sys::spi::get().release_free_memory {
        // SAFETY: the call takes no group (the allocator is process-wide).
        unsafe { f(std::ptr::null_mut()) };
    }
}

/// Returns the allocator's free pages to the operating system (what
/// `malloc_trim(0)` does on glibc; `malloc_zone_pressure_relief` on macOS).
pub fn release_memory() {
    if let Some(release) = ALLOCATOR_RELEASE.get() {
        release();
    }
    #[cfg(target_os = "macos")]
    {
        unsafe extern "C" {
            fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
        }
        // SAFETY: a null zone means every zone; goal 0 means as much as possible.
        unsafe {
            malloc_zone_pressure_relief(std::ptr::null_mut(), 0);
        }
    }
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        unsafe extern "C" {
            fn malloc_trim(pad: usize) -> i32;
        }
        // SAFETY: glibc's malloc_trim has no preconditions.
        unsafe {
            malloc_trim(0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1 << 20;

    #[test]
    fn release_gate_collects_on_growth_only() {
        let gate = ReleaseGate::new((16 * MB, 25));
        assert!(!gate.should_collect(Some(40 * MB)), "the first reading is the reference");
        assert!(!gate.should_collect(Some(50 * MB)));
        assert!(gate.pending.get());
        assert!(gate.should_collect(Some(56 * MB)));
        assert!(!gate.pending.get());
    }

    #[test]
    fn release_gate_scales_with_the_footprint() {
        let gate = ReleaseGate::new((16 * MB, 25));
        assert!(!gate.should_collect(Some(400 * MB)));
        assert!(!gate.should_collect(Some(480 * MB)), "under 25%");
        assert!(gate.should_collect(Some(500 * MB)));
    }

    #[test]
    fn release_gate_measures_from_the_low_point() {
        let gate = ReleaseGate::new((16 * MB, 25));
        assert!(!gate.should_collect(Some(100 * MB)));
        assert!(!gate.should_collect(Some(60 * MB)));
        assert!(gate.should_collect(Some(76 * MB)));
    }

    #[test]
    fn release_gate_is_not_raised_by_a_collection_that_returned_nothing_yet() {
        let gate = ReleaseGate::new((16 * MB, 25));
        assert!(!gate.should_collect(Some(100 * MB)));
        assert!(gate.should_collect(Some(130 * MB)));
        // Still 130 MB: the freed pages have not gone back to the system.
        assert!(gate.should_collect(Some(130 * MB)));
    }

    #[test]
    fn release_gate_without_a_threshold_or_a_footprint_always_collects() {
        assert!(ReleaseGate::new((0, 0)).should_collect(Some(100 * MB)));
        assert!(ReleaseGate::new((16 * MB, 25)).should_collect(None));
    }

    #[test]
    fn release_gate_measures_from_readings_that_collected_nothing() {
        let gate = ReleaseGate::new((16 * MB, 25));
        gate.observe(40 * MB);
        assert!(!gate.pending.get(), "a reading alone leaves nothing pending");
        assert!(gate.should_collect(Some(60 * MB)), "20 MB above the observed low point");
    }

    #[test]
    fn release_gate_defers_only_what_is_due() {
        let gate = ReleaseGate::new((16 * MB, 25));
        gate.defer_if_due(Some(40 * MB));
        assert!(!gate.pending.get(), "the first reading is the reference");
        gate.defer_if_due(Some(50 * MB));
        assert!(!gate.pending.get(), "under the threshold");
        gate.defer_if_due(Some(56 * MB));
        assert!(gate.pending.get(), "past it");
        gate.pending.set(false);
        gate.defer_if_due(Some(30 * MB));
        assert!(!gate.pending.get());
        assert!(gate.should_collect(Some(46 * MB)), "measured from the deferral's reading");
        gate.pending.set(false);
        gate.defer_if_due(None);
        assert!(gate.pending.get(), "without a footprint, as a close collects");
    }

    #[test]
    fn release_gate_defer_keeps_a_pending_collection() {
        let gate = ReleaseGate::new((16 * MB, 25));
        assert!(!gate.should_collect(Some(40 * MB)));
        assert!(gate.pending.get());
        gate.defer_if_due(Some(41 * MB));
        assert!(gate.pending.get(), "a close left it pending");
    }

    #[test]
    fn release_gate_ceiling_is_a_multiple_of_the_gate() {
        let gate = ReleaseGate::new((16 * MB, 25));
        assert!(!gate.should_collect(Some(40 * MB)));
        assert!(gate.should_collect(Some(60 * MB)), "due: left to an idle moment");
        assert!(!gate.past_ceiling(Some(60 * MB)));
        assert!(!gate.past_ceiling(Some(100 * MB)), "64 MB = 4 x 16 MB, and 100% of 40 MB, not reached");
        assert!(gate.past_ceiling(Some(104 * MB)), "past 4 x the gate: collected at once");
        assert!(ReleaseGate::new((0, 0)).past_ceiling(Some(100 * MB)), "no gate: every close collects");
        assert!(gate.past_ceiling(None), "no footprint: collects");
        gate.set_growth((8 * MB, 0));
        assert_eq!(gate.ceiling.get(), (32 * MB, 0));
    }

    #[test]
    fn release_gate_collects_a_close_after_one_left_waiting() {
        // A process that never idles: the first close past the gate leaves
        // its collection to an idle moment, the next one collects.
        let mut gate = ReleaseGate::new((16 * MB, 25));
        gate.put_off_limit = 1;
        assert!(!gate.should_collect(Some(40 * MB)));
        assert!(gate.should_collect(Some(60 * MB)));
        assert!(!gate.collect_due_now(Some(60 * MB)), "the first one waits");
        assert!(gate.collect_due_now(Some(62 * MB)), "the next one collects");
        gate.put_off.set(0); // what `Engine::settle` does
        assert!(!gate.collect_due_now(Some(60 * MB)), "an idle collection starts the count again");
        gate.forked();
        assert_eq!(gate.put_off.get(), 0);
        // A limit of 2 lets two wait.
        gate.put_off_limit = 2;
        assert!(!gate.collect_due_now(Some(60 * MB)));
        assert!(!gate.collect_due_now(Some(60 * MB)));
        assert!(gate.collect_due_now(Some(60 * MB)));
        // Past the ceiling collects regardless.
        gate.put_off.set(0);
        assert!(gate.collect_due_now(Some(200 * MB)));
    }

    #[test]
    fn release_gate_after_a_fork_starts_from_the_next_reading() {
        let gate = ReleaseGate::new((16 * MB, 25));
        assert!(!gate.should_collect(Some(400 * MB)));
        gate.forked();
        assert!(!gate.should_collect(Some(500 * MB)));
        assert!(!gate.should_collect(Some(5 * MB)));
        assert!(gate.should_collect(Some(21 * MB)));
    }

    #[test]
    fn process_footprint_reads_something_on_macos() {
        if cfg!(target_os = "macos") {
            assert!(process_footprint().is_some_and(|f| f > MB));
        }
    }
}

pub type WrapperPropertyHook = for<'a, 'b> fn(&'a Scope<'b>, Object<'b>);

thread_local! {
    static WRAPPER_PROPERTY_HOOK: Cell<Option<WrapperPropertyHook>> = const { Cell::new(None) };
}

unsafe extern "C" fn wrapper_property_added(ctx: sys::JSContextRef, object: sys::JSObjectRef) {
    let Some(hook) = WRAPPER_PROPERTY_HOOK.get() else { return };
    // SAFETY: called by JSC on the VM's thread, with live arguments and the lock held.
    unsafe {
        crate::class::guard_in(ctx, crate::class::wrapper_realm(object), std::ptr::null_mut(), (), |scope| {
            hook(scope, Object::from_raw(ctx, object));
            Ok(())
        })
    }
}

/// Announces names that wrappers of a class made with
/// `ClassDef::named_properties_are_announced` may now answer (a document gained
/// an element named `name`): JavaScriptCore drops the inline caches and
/// compiled code that assumed no such property. Cheap when nothing watches the
/// name; safe to call with the DOM borrowed (it runs no JavaScript).
#[derive(Clone)]
pub struct ImpureNames(std::rc::Weak<EngineInner>);

impl ImpureNames {
    pub fn announce(&self, name: &str) {
        let Some(engine) = self.0.upgrade() else { return };
        if engine.is_shut_down() {
            return;
        }
        if let Some(add) = sys::spi::get().add_impure_property {
            let name = crate::JsString::new(name);
            // SAFETY: the engine's root context is alive while the engine is.
            unsafe { add(engine.root_ctx(), name.as_raw()) };
        }
    }
}

impl Engine {
    pub fn impure_names(&self) -> ImpureNames {
        ImpureNames(Rc::downgrade(&self.inner))
    }
}

impl<'s> crate::Scope<'s> {
    pub fn impure_names(&self) -> ImpureNames {
        ImpureNames(Rc::downgrade(self.engine_inner()))
    }
}
