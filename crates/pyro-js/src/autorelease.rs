//! Bound Objective-C temporaries to a synchronous JSC entry, including the
//! microtasks it drains. Module work reached through the C API can autorelease
//! JSContext/JSVirtualMachine wrappers even outside the Objective-C shim. Those
//! wrappers retain the VM: leaving them in the thread's fallback pool postpones
//! finalizers until after EngineInner and its native finalization queue are gone.

use std::os::raw::c_void;

/// Keep this guard local to one call frame so pools are always popped in LIFO
/// order, including on Rust unwinding. Never store it in a realm or engine:
/// their lifetimes can overlap without being nested.
#[cfg(target_os = "macos")]
pub(crate) struct Pool {
    pool: *mut c_void,
    tls: *const crate::engine::CallbackTls,
}

/// No Objective-C runtime elsewhere: nothing autoreleases.
#[cfg(not(target_os = "macos"))]
pub(crate) struct Pool(std::marker::PhantomData<*mut c_void>);

#[cfg(not(target_os = "macos"))]
impl Pool {
    pub(crate) fn new() -> Self {
        Self(std::marker::PhantomData)
    }
    pub(crate) fn new_with(_tls: &'static crate::engine::CallbackTls) -> Self {
        Self(std::marker::PhantomData)
    }
}

#[cfg(target_os = "macos")]
impl Pool {
    #[inline]
    pub(crate) fn new() -> Self {
        if pyro_jsc_sys::SOURCE_BUILD {
            return Self { pool: std::ptr::null_mut(), tls: std::ptr::null() };
        }
        Self::new_with(crate::engine::callback_tls())
    }

    #[inline]
    pub(crate) fn new_with(tls: &'static crate::engine::CallbackTls) -> Self {
        if pyro_jsc_sys::SOURCE_BUILD || tls.pool_active.get() {
            return Self { pool: std::ptr::null_mut(), tls: std::ptr::null() };
        }
        tls.pool_active.set(true);
        // SAFETY: paired with Drop on this thread; the raw pointer is !Send.
        Self { pool: unsafe { pyro_jsc_sys::autorelease::objc_autoreleasePoolPush() }, tls }
    }
}

#[cfg(target_os = "macos")]
impl Drop for Pool {
    #[inline]
    fn drop(&mut self) {
        if self.tls.is_null() {
            return;
        }
        // SAFETY: `tls` is `&'static CallbackTls` on this thread; `pool` was pushed above.
        unsafe {
            pyro_jsc_sys::autorelease::objc_autoreleasePoolPop(self.pool);
            (*self.tls).pool_active.set(false);
        }
    }
}
