//! Network Information (`navigator.connection`, `NetworkInformation`, with Save-Data's `saveData`) and the Device Memory
//! API's `navigator.deviceMemory`, for windows and workers. The connection object is made in JS
//! (network_information.js) and reports an unmeasured network; see there.

use std::rc::Rc;

use pyro_js::{ClassDef, JsClass, JsError, JsResult, Scope, Value};

use crate::lazy_module::{lazy_globals, LazyModule};
use crate::page::PageDom;
use crate::window::WindowHost;

static MODULE: LazyModule = LazyModule {
    key: "lpNetworkInformation",
    source: include_str!("network_information.js"),
    url: "pyro://internal/network_information.js",
    natives: None,
};

pub(crate) fn define_globals<W: JsClass>(def: &mut ClassDef<W>)
where
    W::Data: WindowHost,
{
    lazy_globals!(def, MODULE, "NetworkInformation");
}

/// `navigator.connection` of a window or worker realm ([SameObject]).
pub(crate) fn connection<'s>(s: &Scope<'s>, page: &Rc<PageDom>) -> JsResult<Value<'s>> {
    if page.is_disposed() {
        return Err(JsError::ContextDestroyed);
    }
    MODULE.module(s, page)?.get("connection")
}

/// `navigator.deviceMemory` (Device Memory API): the approximate RAM in GiB, which the spec rounds down to a power of two
/// and clamps against fingerprinting. Chrome reports at most 8; the machine's memory is read where the OS says so.
pub(crate) fn device_memory() -> f64 {
    let gib = physical_memory_bytes().map_or(8.0, |b| b as f64 / (1u64 << 30) as f64);
    // Largest power of two not above the amount, within the 0.25..=8 range browsers report.
    let mut value = 0.25;
    while value * 2.0 <= gib && value < 8.0 {
        value *= 2.0;
    }
    value
}

#[cfg(target_os = "macos")]
fn physical_memory_bytes() -> Option<u64> {
    extern "C" {
        fn sysctlbyname(
            name: *const std::os::raw::c_char,
            oldp: *mut std::os::raw::c_void,
            oldlenp: *mut usize,
            newp: *mut std::os::raw::c_void,
            newlen: usize,
        ) -> i32;
    }
    let mut bytes: u64 = 0;
    let mut len = std::mem::size_of::<u64>();
    // SAFETY: a NUL-terminated name and a u64 of the length passed.
    let rc = unsafe {
        sysctlbyname(c"hw.memsize".as_ptr(), (&mut bytes as *mut u64).cast(), &mut len, std::ptr::null_mut(), 0)
    };
    (rc == 0 && bytes > 0).then_some(bytes)
}

#[cfg(target_os = "linux")]
fn physical_memory_bytes() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let kib: u64 = text.lines().find_map(|l| l.strip_prefix("MemTotal:"))?.trim().trim_end_matches("kB").trim().parse().ok()?;
    Some(kib * 1024)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn physical_memory_bytes() -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    #[test]
    fn device_memory_is_a_power_of_two_in_range() {
        let v = super::device_memory();
        assert!((0.25..=8.0).contains(&v));
        assert_eq!(v.log2().fract(), 0.0);
    }
}
