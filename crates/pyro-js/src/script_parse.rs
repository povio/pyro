//! A parse-only JavaScript syntax check that needs no engine or realm of the caller's: for code
//! on a thread of its own (the network thread's Opaque Response Blocking) that must know whether
//! a cross-origin response body is a Script without running it.

use crate::string::JsString;
use pyro_jsc_sys as sys;
use std::cell::Cell;
use std::ptr;

thread_local! {
    /// This thread's context, made on first use and kept for the thread's life (its own context
    /// group: nothing of any other thread's heap is touched). Never released: a thread that ends
    /// leaves its heap to process exit rather than tearing a VM down from a thread-local
    /// destructor.
    static CONTEXT: Cell<sys::JSGlobalContextRef> = const { Cell::new(ptr::null_mut()) };
}

/// Whether `source` parses as a classic Script (ECMAScript ParseText with the Script goal):
/// nothing runs and nothing is evaluated.
pub fn script_parses(source: &str) -> bool {
    crate::engine::configure_process();
    let ctx = CONTEXT.with(|c| {
        if c.get().is_null() {
            // SAFETY: plain object creation; the context is this thread's for good.
            c.set(unsafe { sys::JSGlobalContextCreateInGroup(sys::JSContextGroupCreate(), ptr::null()) });
        }
        c.get()
    });
    if ctx.is_null() {
        // No context: nothing is known, so the caller's check lets the response through.
        return true;
    }
    let text = JsString::new(source);
    let mut exception = ptr::null();
    // SAFETY: `ctx` is live and this thread's; `text` outlives the call.
    unsafe { sys::JSCheckScriptSyntax(ctx, text.as_raw(), ptr::null(), 1, &mut exception) }
}

#[cfg(test)]
mod tests {
    use super::script_parses;

    #[test]
    fn scripts_parse_and_text_does_not() {
        assert!(script_parses("window.x = 1;\n"));
        assert!(script_parses(""));
        assert!(script_parses("<!-- an HTML-like comment line\nvar x = 1;"));
        assert!(!script_parses("hello, world!"));
        assert!(!script_parses("<!DOCTYPE html><html></html>"));
        assert!(!script_parses(")]}'\n{}"));
    }
}
