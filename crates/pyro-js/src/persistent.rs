//! GC roots for values stored outside the native stack.

use crate::engine::{self, EngineInner};
use crate::realm::Scope;
use crate::value::Value;
use pyro_jsc_sys as sys;
use std::rc::{Rc, Weak};

const UNROOTED: u32 = u32::MAX;

/// A strong, GC-protected reference to a JavaScript value.
///
/// Backed by the engine's single protected [`HeldValues`] array: each handle
/// owns one 8-byte slot in that array (no per-handle entry in JSC's global
/// protect hash table, so eden GCs don't walk all live handles as roots, and
/// create/drop avoid hash-table churn). Primitives/immediates (`is_non_cell`)
/// need no slot at all.
///
/// Safe to drop at any time: after engine shutdown (which destroys the VM even
/// if `Persistent`s remain, e.g. inside closure payloads) it is inert. Clone
/// allocates its own slot (or copies the raw bits for an immediate). `!Send`:
/// it may only be used and dropped on the engine thread. Reachability through
/// a `Persistent` is invisible to the GC's cycle detection: do not let a value
/// protected by a native object reference that native object's wrapper, or
/// both leak; use hidden properties for wrapper-owned JS state instead.
pub struct Persistent {
    raw: sys::JSValueRef,
    /// Slot index in `engine.held`, or [`UNROOTED`] for an immediate / unrooted handle.
    index: u32,
    /// Weak: a Persistent (e.g. captured by a closure payload) must not keep
    /// the engine, and so the VM it lives in, alive.
    engine: Weak<EngineInner>,
}

impl Persistent {
    #[inline]
    pub fn new(scope: &Scope<'_>, value: Value<'_>) -> Persistent {
        Self::new_in(scope.engine_inner(), value.raw)
    }

    /// Protects a raw value using this thread's engine; `None` without one.
    ///
    /// # Safety
    /// `raw` must be a live value of this thread's engine.
    pub(crate) unsafe fn from_raw(ctx: sys::JSContextRef, raw: sys::JSValueRef) -> Option<Persistent> {
        let engine = engine::engine_for_ctx(ctx)?;
        Some(Self::new_in(&engine, raw))
    }

    #[inline]
    fn new_in(engine: &Rc<EngineInner>, raw: sys::JSValueRef) -> Persistent {
        if crate::value::is_non_cell(raw) {
            return Persistent { raw, index: UNROOTED, engine: Rc::downgrade(engine) };
        }
        let index = engine.held.borrow_mut().insert(engine.root_ctx(), raw);
        Persistent { raw, index, engine: Rc::downgrade(engine) }
    }

    /// The value, usable within `scope`.
    #[inline]
    pub fn get<'s>(&self, scope: &Scope<'s>) -> Value<'s> {
        debug_assert!(
            std::ptr::eq(self.engine.as_ptr(), Rc::as_ptr(scope.engine_inner())),
            "Persistent used with another engine"
        );
        // SAFETY: protected value of the same VM; the scope's ctx is live.
        unsafe { Value::from_raw(scope.ctx, self.raw) }
    }

    #[inline]
    pub fn as_raw(&self) -> sys::JSValueRef {
        self.raw
    }

    /// Identity comparison (same JS value bits, e.g. same object).
    #[inline]
    pub fn ptr_eq(&self, other: &Persistent) -> bool {
        self.raw == other.raw
    }
}

impl Clone for Persistent {
    fn clone(&self) -> Self {
        if crate::value::is_non_cell(self.raw) {
            return Persistent { raw: self.raw, index: UNROOTED, engine: self.engine.clone() };
        }
        // An unrooted handle (`unroot`) clones into a rooted one.
        let index = match self.engine.upgrade().filter(|e| !e.is_shut_down()) {
            Some(e) => e.held.borrow_mut().insert(e.root_ctx(), self.raw),
            None => UNROOTED,
        };
        Persistent { raw: self.raw, index, engine: self.engine.clone() }
    }
}

impl Drop for Persistent {
    fn drop(&mut self) {
        // Never called from inside a JSC finalizer: wrapper payloads are dropped
        // at safe points (see class::drain_finalized). After engine shutdown the
        // VM is gone and nothing is protected.
        if self.index == UNROOTED {
            return;
        }
        let Some(engine) = self.engine.upgrade().filter(|e| !e.is_shut_down()) else { return };
        if let Ok(mut held) = engine.held.try_borrow_mut() {
            held.remove(engine.root_ctx(), self.index);
        };
    }
}

impl Persistent {
    /// Gives up the handle's root: from now on something else must keep the
    /// value alive (a lingering realm's global object, which holds its
    /// former roots in a hidden array, `Realm::linger`). The handle then
    /// reads the value while that holds and never unroots it.
    pub(crate) fn unroot(&mut self) {
        if self.index != UNROOTED {
            let idx = self.index;
            self.index = UNROOTED;
            if let Some(engine) = self.engine.upgrade().filter(|e| !e.is_shut_down()) {
                if let Ok(mut held) = engine.held.try_borrow_mut() {
                    held.remove(engine.root_ctx(), idx);
                }
            }
        }
    }
}

impl std::fmt::Debug for Persistent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Persistent({:p})", self.raw)
    }
}

/// A value kept alive, like a [`Persistent`], for as long as the handle
/// lives, backed by the engine's single protected [`HeldValues`] array.
pub struct HeldValue {
    raw: sys::JSValueRef,
    index: u32,
    engine: Weak<EngineInner>,
}

/// The engine's array of [`HeldValue`]s / [`Persistent`]s and its free slots.
#[derive(Default)]
pub(crate) struct HeldValues {
    array: Option<sys::JSObjectRef>,
    len: u32,
    free: Vec<u32>,
}

impl HeldValues {
    #[inline]
    pub(crate) fn insert(&mut self, root: sys::JSContextRef, raw: sys::JSValueRef) -> u32 {
        // SAFETY: the root context is live; the array is created in it (whose
        // prototypes no page script can reach, so the store below runs no
        // script) and protected for the engine's lifetime.
        let array = *self.array.get_or_insert_with(|| unsafe {
            let array = sys::JSObjectMakeArray(root, 0, std::ptr::null(), std::ptr::null_mut());
            sys::JSValueProtect(root, array as sys::JSValueRef);
            array
        });
        let index = self.free.pop().unwrap_or_else(|| {
            let i = self.len;
            self.len += 1;
            i
        });
        // SAFETY: as above; `raw` is a live value of the same VM.
        unsafe { sys::JSObjectSetPropertyAtIndex(root, array, index, raw, std::ptr::null_mut()) };
        index
    }

    #[inline]
    pub(crate) fn remove(&mut self, root: sys::JSContextRef, index: u32) {
        let Some(array) = self.array else { return };
        // SAFETY: the engine's live array; undefined keeps it dense.
        unsafe {
            sys::JSObjectSetPropertyAtIndex(
                root,
                array,
                index,
                crate::value::undefined_raw(root),
                std::ptr::null_mut(),
            )
        };
        self.free.push(index);
    }

    /// With no value held: drops the array and its protection, as before the
    /// first value. `false`, changing nothing, while one is held.
    pub(crate) fn reset(&mut self, root: sys::JSContextRef) -> bool {
        if self.free.len() != self.len as usize {
            return false;
        }
        if let Some(array) = self.array.take() {
            // SAFETY: the array was protected in the live root context.
            unsafe { sys::JSValueUnprotect(root, array as sys::JSValueRef) };
        }
        self.len = 0;
        self.free.clear();
        true
    }
}

impl HeldValue {
    #[inline]
    pub fn new(scope: &Scope<'_>, value: Value<'_>) -> HeldValue {
        let engine = scope.engine_inner();
        if crate::value::is_non_cell(value.raw) {
            return HeldValue { raw: value.raw, index: UNROOTED, engine: Rc::downgrade(engine) };
        }
        let index = engine.held.borrow_mut().insert(engine.root_ctx(), value.raw);
        HeldValue { raw: value.raw, index, engine: Rc::downgrade(engine) }
    }

    /// The value, usable within `scope`.
    #[inline]
    pub fn get<'s>(&self, scope: &Scope<'s>) -> Value<'s> {
        debug_assert!(
            std::ptr::eq(self.engine.as_ptr(), Rc::as_ptr(scope.engine_inner())),
            "HeldValue used with another engine"
        );
        // SAFETY: held by the engine's array, same VM; the scope's ctx is live.
        unsafe { Value::from_raw(scope.ctx, self.raw) }
    }
}

impl Drop for HeldValue {
    fn drop(&mut self) {
        if self.index == UNROOTED {
            return;
        }
        // Dropped at safe points, as `Persistent`s are; after engine shutdown
        // the VM is gone and nothing is held.
        let Some(engine) = self.engine.upgrade().filter(|e| !e.is_shut_down()) else { return };
        if let Ok(mut held) = engine.held.try_borrow_mut() {
            held.remove(engine.root_ctx(), self.index);
        };
    }
}

impl std::fmt::Debug for HeldValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "HeldValue({:p} at {})", self.raw, self.index)
    }
}

/// A growable list of rooted values for temporary heap collections.
#[derive(Default, Clone, Debug)]
pub struct RootedVec {
    items: Vec<Persistent>,
}

impl RootedVec {
    pub fn new() -> RootedVec {
        RootedVec { items: Vec::new() }
    }
    pub fn push(&mut self, scope: &Scope<'_>, v: Value<'_>) {
        self.items.push(Persistent::new(scope, v));
    }
    pub fn len(&self) -> usize {
        self.items.len()
    }
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
    pub fn get<'s>(&self, scope: &Scope<'s>, i: usize) -> Option<Value<'s>> {
        self.items.get(i).map(|p| p.get(scope))
    }
    pub fn iter<'a, 's>(&'a self, scope: &'a Scope<'s>) -> impl Iterator<Item = Value<'s>> + 'a {
        self.items.iter().map(move |p| p.get(scope))
    }

    /// Raw values for a call; every element stays protected by `self`.
    /// Uses an inline stack buffer for up to 8 arguments.
    #[inline]
    pub(crate) fn with_raw<R>(&self, f: impl FnOnce(&[sys::JSValueRef]) -> R) -> R {
        if self.items.is_empty() {
            return f(&[]);
        }
        if self.items.len() <= 8 {
            let mut inline = [std::mem::MaybeUninit::<sys::JSValueRef>::uninit(); 8];
            for (slot, p) in inline.iter_mut().zip(&self.items) {
                slot.write(p.as_raw());
            }
            // SAFETY: the first `self.items.len()` slots were initialized above.
            let slice = unsafe { std::slice::from_raw_parts(inline.as_ptr().cast::<sys::JSValueRef>(), self.items.len()) };
            f(slice)
        } else {
            let raw: Vec<sys::JSValueRef> = self.items.iter().map(|p| p.as_raw()).collect();
            f(&raw)
        }
    }
}
