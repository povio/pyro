//! Patch 0050: the parse of nested `[` and `{` is linear in the text, and a parse that
//! ran out of stack ends at once. Without it each level of an unclosed `[[[[...` parsed
//! its inner levels again as a pattern and as a member expression (24 levels took 2 s and
//! 1.2 GB, 28 took 15 GB, 60,000 killed the process), so a regression shows as a test that
//! never ends or is killed, not as a wall clock assertion. The shapes the parser also had to remember
//! successes for (a literal that parses as an expression and again as a pattern, an arrow function's
//! parameters) are counted instead: JSParserWorkTotal is how many AssignmentExpressions the parsers of
//! this thread entered, which is what the retries multiplied.
#![cfg(all(pyro_jsc_source, pyro_jsc_parser_work_counter))]

use pyro_jsc_sys::*;
use std::ffi::CString;
use std::sync::{Mutex, MutexGuard, Once};

/// One test at a time, with the options pyro runs with (as `fork.rs`: JavaScriptCore reads them when the first VM is made).
fn serial() -> MutexGuard<'static, ()> {
    static SERIAL: Mutex<()> = Mutex::new(());
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        std::env::set_var("JSC_usePollingTraps", "true");
        std::env::set_var("JSC_useMachForExceptions", "false");
    });
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

/// `Ok(value as a string)` or `Err("Name: message")` of evaluating `src` in a new global object.
fn eval(src: &str) -> Result<String, String> {
    unsafe {
        let ctx = JSGlobalContextCreate(core::ptr::null_mut());
        let src = CString::new(src).unwrap();
        let script = JSStringCreateWithUTF8CString(src.as_ptr());
        let mut exc: JSValueRef = core::ptr::null();
        let v = JSEvaluateScript(ctx, script, core::ptr::null_mut(), core::ptr::null_mut(), 1, &mut exc);
        JSStringRelease(script);
        let failed = !exc.is_null();
        let s = JSValueToStringCopy(ctx, if failed { exc } else { v }, core::ptr::null_mut());
        let mut buf = vec![0u8; JSStringGetMaximumUTF8CStringSize(s)];
        let n = JSStringGetUTF8CString(s, buf.as_mut_ptr().cast(), buf.len());
        JSStringRelease(s);
        JSGlobalContextRelease(ctx);
        let text = String::from_utf8_lossy(&buf[..n.saturating_sub(1)]).into_owned();
        if failed { Err(text) } else { Ok(text) }
    }
}

#[test]
fn unclosed_nested_literals_are_errors_in_linear_time() {
    let _serial = serial();
    // Every prefix that begins an ambiguous construct: array and object literals that may be
    // patterns, parenthesized and spread forms of them, an arrow function's defaults.
    for prefix in ["[", "[a,", "[a=[b=", "[{a:", "({a:", "({[", "(a=[", "f(...[", "({a=({b=", "[...["] {
        for n in [28usize, 1000, 60_000] {
            let err = eval(&prefix.repeat(n)).expect_err(prefix);
            // Chrome: SyntaxError for what fits the stack, RangeError past it.
            assert!(err.starts_with("SyntaxError") || err.starts_with("RangeError"), "{prefix} x {n}: {err}");
        }
    }
}

#[test]
fn unclosed_nesting_stops_at_the_same_error_for_a_bad_token_inside() {
    let _serial = serial();
    // The error is not at the end of the text: the retries must not parse the inner levels again either.
    for n in [40usize, 5000] {
        let err = eval(&format!("{}{}", "[{a:".repeat(n), ")")).unwrap_err();
        assert!(err.starts_with("SyntaxError") || err.starts_with("RangeError"), "{err}");
        let err = eval(&format!("{}1 +{}", "[".repeat(n), "]".repeat(n))).unwrap_err();
        assert!(err.starts_with("SyntaxError") || err.starts_with("RangeError"), "{err}");
    }
}

#[test]
fn past_the_stack_a_closed_literal_is_a_range_error_at_once() {
    let _serial = serial();
    // 20,000 levels do not fit any stack: the result is the stack error, as in Chrome.
    for (open, close) in [("[", "]"), ("({a:", "})"), ("(", ")")] {
        let err = eval(&format!("{}1{}", open.repeat(20_000), close.repeat(20_000))).unwrap_err();
        assert!(err.starts_with("RangeError"), "{open}: {err}");
    }
}

#[test]
fn valid_nested_code_still_parses_and_runs() {
    let _serial = serial();
    // Below any real nesting, in every shape that retries.
    assert_eq!(eval(&format!("{}1{}.length", "[".repeat(500), "]".repeat(500))).unwrap(), "1");
    assert_eq!(eval(&format!("({}1{})", "({a:".repeat(300), "})".repeat(300))).unwrap(), "[object Object]");
    // A pattern that is an expression first, and an expression that is not a pattern.
    assert_eq!(eval("var a, b, c; [a, [b, {c = 3}]] = [1, [2, {}]]; a + b + c").unwrap(), "6");
    assert_eq!(eval("var x = {}; [[x.y]] = [[5]]; x.y").unwrap(), "5");
    assert_eq!(eval("var r = [[1, 2].length]; r[0]").unwrap(), "2");
    assert_eq!(eval("var a; [[a].length] = [1]; typeof a").unwrap(), "undefined");
    assert_eq!(eval("var o = {}; [{a: o.p = 7}.a] = [0]; o.p").unwrap(), "7");
    // Arrow functions: defaults with literals, a pattern parameter that is not an expression.
    assert_eq!(eval("(({a = 1}, [b = 2]) => a + b)({}, [])").unwrap(), "3");
    assert_eq!(eval("((a = [1, [2]], b = {c: [3]}) => a[1][0] + b.c[0])()").unwrap(), "5");
    assert_eq!(eval("((a = (b = [1]) => b) => a()[0])()").unwrap(), "1");
    assert_eq!(eval("(async ({a = [1]}) => a)({}) instanceof Promise").unwrap(), "true");
    // The same text parsed again in another context (the failure of one is not the other's).
    assert_eq!(eval("function* g() { var x = [yield 1]; return x; } typeof g").unwrap(), "function");
    assert!(eval("[{a = 1}]").is_err(), "a cover initializer outside a pattern stays an error");
    assert!(eval("({a = 1})").is_err());
    assert!(eval("for (var i = 0, x = [{a = 1}]; false;);").is_err());
    assert_eq!(eval("var q; for ([q] of [[8]]); q").unwrap(), "8");
    assert_eq!(eval("var z; for ({z = 4} of [{}]); z").unwrap(), "4");
}

unsafe extern "C" {
    /// Patch 0050: the AssignmentExpressions the parsers of this thread entered so far.
    fn JSParserWorkTotal() -> u64;
}

/// How many AssignmentExpressions parsing `src` entered (the context's own start-up parses are in `base`).
fn work(src: &str, base: u64) -> u64 {
    let before = unsafe { JSParserWorkTotal() };
    let _ = eval(src);
    unsafe { JSParserWorkTotal() - before }.saturating_sub(base)
}

fn shape(kind: &str, n: usize) -> String {
    match kind {
        // A literal that is an expression first and a pattern after (`=` follows), nested.
        "default patterns" => format!("{}a{}", "[a=".repeat(n), "=1]".repeat(n)),
        "object defaults" => format!("{}a{}", "[{a=[".repeat(n), "] = 1}]".repeat(n)),
        "assignment chain" => format!("{}[{{}}]", "[{}]=".repeat(n)),
        // Arrow functions whose parameters have arrow functions, patterns and defaults in them.
        "arrow defaults" => format!("{}1{}", "(a=".repeat(n), ")=>1".repeat(n)),
        "async arrow defaults" => format!("{}1{}", "async (a=[".repeat(n), "])=>1".repeat(n)),
        "array pattern parameters" => format!("{}1{}", "([a=(".repeat(n), ")]) => 0".repeat(n)),
        "object pattern parameters" => format!("{}1{}", "({a=(".repeat(n), ")}) => 0".repeat(n)),
        // Failing late, not at the end of the text.
        "unclosed defaults" => format!("{}a{}}}", "[a=".repeat(n), "=1]".repeat(n)),
        "unclosed arrow defaults" => format!("{}}}", "(a=(a=".repeat(n)),
        "unclosed objects" => format!("{}a]", "[{a:".repeat(n)),
        "unclosed async" => format!("{}1", "async (a=[".repeat(n)),
        _ => unreachable!(),
    }
}

#[test]
fn nested_ambiguous_literals_and_arrow_parameters_are_parsed_once_per_level() {
    let _serial = serial();
    let base = work("1", 0);
    for kind in [
        "default patterns",
        "object defaults",
        "assignment chain",
        "arrow defaults",
        "async arrow defaults",
        "array pattern parameters",
        "object pattern parameters",
        "unclosed defaults",
        "unclosed arrow defaults",
        "unclosed objects",
        "unclosed async",
    ] {
        let (small, large) = (work(&shape(kind, 100), base), work(&shape(kind, 200), base));
        // The work of the retries multiplied per level (these shapes took 2^n); now it is a few
        // AssignmentExpressions per level (measured: 2 to 12), and doubling the nesting doubles it.
        assert!(small <= 16 * 100, "{kind}: {small} AssignmentExpressions at 100 levels");
        assert!(large <= 2 * small + 64, "{kind}: {small} at 100 levels, {large} at 200: not linear");
    }
}

#[test]
fn a_generic_or_valid_nesting_keeps_its_meaning_through_what_is_remembered() {
    let _serial = serial();
    // The results the parser takes from its memory give the same program as parsing again.
    assert_eq!(eval("var a, b; [a=[b=2]=[3]] = []; [a, b].join()").unwrap(), "3,3");
    assert_eq!(eval("var r = []; ((a = [r.push(1), {x: (b = [2]) => b}], c = ({d = 3} = {}) => d) => a[1].x())()").unwrap().len() > 0, true);
    assert_eq!(eval("var o = {}; [{a: o.p = 7}.a, [o.q] = [8]] = [0, [0]]; o.p + o.q").unwrap(), "7");
    assert_eq!(eval("((a, b = [a]) => b[0])(5)").unwrap(), "5");
    assert_eq!(eval("(async (x = [1, {y: 2}]) => x[1].y)() instanceof Promise").unwrap(), "true");
    // await and yield stay what the real scope says, whatever a pre-check's more permissive scope accepted.
    assert!(eval("async function f() { (a = (await) => 1); }").is_err());
    assert!(eval("function* g() { (a = async (b, yield) => 1) => 2; }").is_err());
    assert!(eval("class C { static { ([await]) => 1 } }").is_err());
    // What the old parser let through because the function cache carried the verdict of the pre-check's laxer scope
    // into the real parse (Chrome: SyntaxError, "Yield expression not allowed in formal parameter"):
    assert!(eval("function* g() { (a = (yield) => 1) => 2 }").is_err());
    assert!(eval("function* g() { (((a = ({b = yield}) => 1) => 2)) }").is_err());
    // ...and the valid neighbours, which are what they were.
    assert!(eval("function g() { return (((a = (yield) => 1) => 2)) }").is_ok());
    assert!(eval("function* g() { return (((a = (b = () => 1) => 1) => 2)) }").is_ok());
    assert!(eval("(((a = (await) => 1) => 2))").is_ok());
}
