//! A parse-only JavaScript syntax check that needs no engine or realm of the caller's: for code
//! on a thread of its own (the network thread's Opaque Response Blocking) that must know whether
//! a cross-origin response body is a Script without running it.
//!
//! What it can reach: the only input is the text it is given (the decoded body of a cross-origin
//! no-cors response; the caller bounds its length, `pyro_net::orb::WHOLE_BODY_MAX`) and the only
//! state is one context in a context group of its own, on a thread of its own that runs nothing
//! else. No page, realm, object, host function, module loader hook or timer of any other VM is
//! reachable (a JavaScriptCore heap is per context group, and the context has no global class and
//! no callbacks), and nothing is ever evaluated: `JSCheckScriptSyntax` stops after the parser, so
//! the text is not run, not even a top-level expression.
//!
//! One thread and one VM for the whole process, not one per caller: each network thread (one per
//! browser context) would otherwise keep a VM heap for as long as it lives, and a thread that ends
//! leaves its heap behind. Callers wait for the answer with a limit and fail closed: a parser that
//! cannot answer in time, or cannot start, says "does not parse" (the response is blocked).

use crate::string::JsString;
use pyro_jsc_sys as sys;
use std::ptr;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Mutex;
use std::time::Duration;

/// How long a caller waits for a verdict. A parse of the longest body the caller allows takes a
/// small fraction of this; waiting out the limit means the parser is stuck behind other work.
const WAIT: Duration = Duration::from_secs(10);

/// The stack of the parser thread: the parser is recursive, and JavaScriptCore fails a parse that
/// nests past its own stack limit (a `false` answer), which it computes from this thread's real
/// stack, so a roomy one lets ordinary deep code parse.
const STACK: usize = 8 * 1024 * 1024;

struct Job {
    source: String,
    reply: Sender<bool>,
}

struct Worker {
    /// The process that started the thread: a forked child has none of its parent's threads.
    pid: u32,
    jobs: Sender<Job>,
}

static WORKER: Mutex<Option<Worker>> = Mutex::new(None);

/// Whether `source` parses as a classic Script (ECMAScript ParseText with the Script goal):
/// nothing runs and nothing is evaluated. `false` also when the parser could not answer.
pub fn script_parses(source: &str) -> bool {
    let (reply, verdict) = channel();
    let job = Job { source: source.to_owned(), reply };
    {
        let mut worker = WORKER.lock().unwrap_or_else(|e| e.into_inner());
        let pid = std::process::id();
        if worker.as_ref().is_none_or(|w| w.pid != pid) {
            let (jobs, queue) = channel();
            if std::thread::Builder::new().name("pyro-script-parse".into()).stack_size(STACK).spawn(move || serve(queue)).is_err() {
                return false;
            }
            *worker = Some(Worker { pid, jobs });
        }
        if !worker.as_ref().is_some_and(|w| w.jobs.send(job).is_ok()) {
            // The thread is gone (a panic): the next call starts another.
            *worker = None;
            return false;
        }
    }
    verdict.recv_timeout(WAIT).unwrap_or(false)
}

/// The parser thread: one context, made when the first job arrives, answering jobs in order.
fn serve(queue: Receiver<Job>) {
    crate::engine::configure_process();
    // SAFETY: plain object creation; the context belongs to this thread for good and is never
    // released (the thread lives as long as the process).
    let ctx = unsafe { sys::JSGlobalContextCreateInGroup(sys::JSContextGroupCreate(), ptr::null()) };
    for Job { source, reply } in queue {
        let _ = reply.send(!ctx.is_null() && check(ctx, &source));
    }
}

fn check(ctx: sys::JSGlobalContextRef, source: &str) -> bool {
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

    /// Code is parsed, never run: a top-level expression with a side effect does nothing a later
    /// parse could see, and deep nesting is a `false`, not a crash.
    #[test]
    fn nothing_runs_and_deep_nesting_fails_closed() {
        assert!(script_parses("while (true) {}"));
        assert!(script_parses("throw new Error('never')"));
        assert!(!script_parses(&"[".repeat(200_000)));
    }

    /// Callers on several threads share the one parser thread and each gets its own verdict.
    #[test]
    fn concurrent_callers_get_their_own_verdicts() {
        let threads: Vec<_> = (0..8)
            .map(|i| {
                std::thread::spawn(move || {
                    for _ in 0..20 {
                        assert!(script_parses(&format!("var a{i} = {i};")));
                        assert!(!script_parses(&format!("a{i} b{i} c{i}")));
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
    }
}
