//! The regression gate for a bug class: an embedded script module that is made on the page's first use of an interface
//! (after page script ran) and then decides something, or handles a secret, with a function, constructor or prototype
//! method it looked up in the live realm, which the page may have replaced.
//!
//! Three parts:
//! * the inventory: every embedded `.js` file under `crates/` is classified below (eager and pristine by construction,
//!   converted to the realm's pristine intrinsics bundle, or on the explicit `NOT_CONVERTED` allowlist with its reason
//!   and a rank for the follow-up lanes). A new file fails until it is classified; a converted one leaves the list for
//!   good (the list can only shrink);
//! * a lint over the converted modules: no language global, no method of one, is named outside the one
//!   `const { ... } = I;` that takes them from the bundle;
//! * behaviour: for each converted module a realm is made, hostile page script runs first (the language functions the
//!   modules use are replaced by wrappers that note what they are handed and a liar's answers), the module is made by
//!   its first use, and every security decision it makes must equal the unpatched realm's, with no secret noted.
//!
//! Runtime: the three static tests are instant; the behaviour tests make nine realms and run scenarios of a few dozen async
//! calls each (the PBKDF2 derivations are 1000 rounds): expected to take seconds, not minutes, in a debug build. (The same scenarios
//! ran as pages on the lane's try binary, each finishing well inside the runner's page budget; the lane did not run `cargo test`.)
use std::path::Path;

use crate::support::network::Env;

const PRELUDE: &str = include_str!("fixtures/hostile_prelude.js");

/// Evaluated when the realm is made, before any page script: pristine by construction.
const EAGER: &[&str] = &["install.js", "structured_clone.js", "../../pyro-js/src/helpers.js"];

/// Made on first use, but from natives and primitives captured at realm creation (highlights.js: `natives.primitives`).
const PRISTINE_PRIMITIVES: &[&str] = &["highlights.js"];

/// Converted: they take the language from the pristine intrinsics bundle (install.js `intrinsics`), keep what is secret
/// natively, and are linted and exercised below.
const CONVERTED: &[&str] = &["subtle.js", "trusted_types.js", "bluetooth.js", "sframe.js"];

/// Not converted yet: (file relative to `crates/pyro-webapi/src`, rank for the follow-up lanes, why it is still on the
/// list). Rank 1 is a confirmed finding of the r10 sweep owned by another lane, 2 a module with a weaker finding or
/// a native-decision module with glue that touches page data, 3 its decisions are native, 4 compute only.
const NOT_CONVERTED: &[(&str, u8, &str)] = &[
    ("../../pyro-browser/src/navigation.js", 1, "the Navigation API decides canIntercept and the committed URL with URL getters and location.href (secsweep finding 1)"),
    ("cache_storage.js", 1, "Cache.put / match take the stored response's type, status and URL from page-visible properties (secsweep finding 2)"),
    ("service_worker_scope.js", 1, "respondWith takes the response's type, status and URL from page-visible properties; the worker script itself is page code (secsweep finding 2)"),
    ("credentials.js", 2, "create/get are re-checked natively (credentials.rs harden); signal* and the immediate-mediation activation read live JSON (secsweep findings 8, 9)"),
    ("navigator_extras.js", 2, "every decision (permissions, geolocation, clipboard, client hints) is native; the glue still reads live intrinsics for page-visible data"),
    ("rtc_peer_connection.js", 2, "harness-checked (a_certificates_private_key_is_never_handed_to_a_replaced_function): the certificate keys are native now; the connection cap is still bumped before the constructor can throw (secsweep finding 7) and the glue reads live intrinsics"),
    ("../../pyro-browser/src/window/idle.js", 3, "read, not exercised by the harness (no lazy_globals! interface): its decisions (policy, permission, activation, origin) are native; the glue reads live intrinsics for data the page can see"),
    ("audio_worklet_global.js", 3, "read, not exercised by the harness (no lazy_globals! interface): its decisions (policy, permission, activation, origin) are native; the glue reads live intrinsics for data the page can see"),
    ("cookie_store/api.js", 3, "read, not exercised by the harness (no lazy_globals! interface): its decisions (policy, permission, activation, origin) are native; the glue reads live intrinsics for data the page can see"),
    ("cookie_store/events.js", 3, "read, not exercised by the harness (no lazy_globals! interface): its decisions (policy, permission, activation, origin) are native; the glue reads live intrinsics for data the page can see"),
    ("cookie_store/subscriptions.js", 3, "read, not exercised by the harness (no lazy_globals! interface): its decisions (policy, permission, activation, origin) are native; the glue reads live intrinsics for data the page can see"),
    ("eme.js", 3, "harness-checked (every_lazy_interface_loads_the_same_under_hostile_script): its decisions (policy, permission, activation, origin) are native; the glue reads live intrinsics for data the page can see"),
    ("event_source.js", 3, "read, not exercised by the harness (no lazy_globals! interface): its decisions (policy, permission, activation, origin) are native; the glue reads live intrinsics for data the page can see"),
    ("fedcm.js", 3, "read, not exercised by the harness (no lazy_globals! interface): its decisions (policy, permission, activation, origin) are native; the glue reads live intrinsics for data the page can see"),
    ("font_access.js", 3, "harness-checked (every_lazy_interface_loads_the_same_under_hostile_script): its decisions (policy, permission, activation, origin) are native; the glue reads live intrinsics for data the page can see"),
    ("idb.js", 3, "harness-checked (every_lazy_interface_loads_the_same_under_hostile_script): its decisions (policy, permission, activation, origin) are native; the glue reads live intrinsics for data the page can see"),
    ("idle_detection.js", 3, "read, not exercised by the harness (no lazy_globals! interface): its decisions (policy, permission, activation, origin) are native; the glue reads live intrinsics for data the page can see"),
    ("media_devices.js", 3, "read, not exercised by the harness (no lazy_globals! interface): its decisions (policy, permission, activation, origin) are native; the glue reads live intrinsics for data the page can see"),
    ("media_recorder.js", 3, "harness-checked (every_lazy_interface_loads_the_same_under_hostile_script): its decisions (policy, permission, activation, origin) are native; the glue reads live intrinsics for data the page can see"),
    ("media_session.js", 3, "harness-checked (every_lazy_interface_loads_the_same_under_hostile_script): its decisions (policy, permission, activation, origin) are native; the glue reads live intrinsics for data the page can see"),
    ("media_source.js", 3, "harness-checked (every_lazy_interface_loads_the_same_under_hostile_script): its decisions (policy, permission, activation, origin) are native; the glue reads live intrinsics for data the page can see"),
    ("media_stream.js", 3, "harness-checked (every_lazy_interface_loads_the_same_under_hostile_script): its decisions (policy, permission, activation, origin) are native; the glue reads live intrinsics for data the page can see"),
    ("observable.js", 3, "read, not exercised by the harness (no lazy_globals! interface): its decisions (policy, permission, activation, origin) are native; the glue reads live intrinsics for data the page can see"),
    ("opfs/handles.js", 3, "read, not exercised by the harness (no lazy_globals! interface): its decisions (policy, permission, activation, origin) are native; the glue reads live intrinsics for data the page can see"),
    ("opfs/streams.js", 3, "read, not exercised by the harness (no lazy_globals! interface): its decisions (policy, permission, activation, origin) are native; the glue reads live intrinsics for data the page can see"),
    ("payment.js", 3, "harness-checked (every_lazy_interface_loads_the_same_under_hostile_script): its decisions (policy, permission, activation, origin) are native; the glue reads live intrinsics for data the page can see"),
    ("pip.js", 3, "harness-checked (every_lazy_interface_loads_the_same_under_hostile_script): its decisions (policy, permission, activation, origin) are native; the glue reads live intrinsics for data the page can see"),
    ("presentation.js", 3, "harness-checked (every_lazy_interface_loads_the_same_under_hostile_script): its decisions (policy, permission, activation, origin) are native; the glue reads live intrinsics for data the page can see"),
    ("pressure.js", 3, "read, not exercised by the harness (no lazy_globals! interface): its decisions (policy, permission, activation, origin) are native; the glue reads live intrinsics for data the page can see"),
    ("profiler.js", 3, "harness-checked (every_lazy_interface_loads_the_same_under_hostile_script): its decisions (policy, permission, activation, origin) are native; the glue reads live intrinsics for data the page can see"),
    ("remote_playback.js", 3, "harness-checked (every_lazy_interface_loads_the_same_under_hostile_script): its decisions (policy, permission, activation, origin) are native; the glue reads live intrinsics for data the page can see"),
    ("reporting.js", 3, "harness-checked (every_lazy_interface_loads_the_same_under_hostile_script): its decisions (policy, permission, activation, origin) are native; the glue reads live intrinsics for data the page can see"),
    ("sanitizer.js", 3, "harness-checked (every_lazy_interface_loads_the_same_under_hostile_script): its decisions (policy, permission, activation, origin) are native; the glue reads live intrinsics for data the page can see"),
    ("sensors.js", 3, "read, not exercised by the harness (no lazy_globals! interface): its decisions (policy, permission, activation, origin) are native; the glue reads live intrinsics for data the page can see"),
    ("service_worker.js", 3, "read, not exercised by the harness (no lazy_globals! interface): its decisions (policy, permission, activation, origin) are native; the glue reads live intrinsics for data the page can see"),
    ("streams.js", 3, "harness-checked (every_lazy_interface_loads_the_same_under_hostile_script): its decisions (policy, permission, activation, origin) are native; the glue reads live intrinsics for data the page can see"),
    ("text_tracks.js", 3, "harness-checked (every_lazy_interface_loads_the_same_under_hostile_script): its decisions (policy, permission, activation, origin) are native; the glue reads live intrinsics for data the page can see"),
    ("usb.js", 3, "read, not exercised by the harness (no lazy_globals! interface): its decisions (policy, permission, activation, origin) are native; the glue reads live intrinsics for data the page can see"),
    ("wake_lock.js", 3, "read, not exercised by the harness (no lazy_globals! interface): its decisions (policy, permission, activation, origin) are native; the glue reads live intrinsics for data the page can see"),
    ("web_locks.js", 3, "read, not exercised by the harness (no lazy_globals! interface): its decisions (policy, permission, activation, origin) are native; the glue reads live intrinsics for data the page can see"),
    ("websocket.js", 3, "harness-checked (every_lazy_interface_loads_the_same_under_hostile_script): its decisions (policy, permission, activation, origin) are native; the glue reads live intrinsics for data the page can see"),
    ("animations.js", 4, "harness-checked (every_lazy_interface_loads_the_same_under_hostile_script): compute only, no origin, policy or secret handling"),
    ("audio_decoder.js", 4, "harness-checked (every_lazy_interface_loads_the_same_under_hostile_script): compute only, no origin, policy or secret handling"),
    ("audio_encoder.js", 4, "harness-checked (every_lazy_interface_loads_the_same_under_hostile_script): compute only, no origin, policy or secret handling"),
    ("battery.js", 4, "read, not exercised by the harness (no lazy_globals! interface): compute only, no origin, policy or secret handling"),
    ("canvas2d.js", 4, "harness-checked (every_lazy_interface_loads_the_same_under_hostile_script): compute only, no origin, policy or secret handling"),
    ("css_parser_api.js", 4, "harness-checked (every_lazy_interface_loads_the_same_under_hostile_script): compute only, no origin, policy or secret handling"),
    ("decoder_queue.js", 4, "harness-checked (every_lazy_interface_loads_the_same_under_hostile_script): compute only, no origin, policy or secret handling"),
    ("editing_globals.js", 4, "read, not exercised by the harness (no lazy_globals! interface): compute only, no origin, policy or secret handling"),
    ("font_loading.js", 4, "harness-checked (every_lazy_interface_loads_the_same_under_hostile_script): compute only, no origin, policy or secret handling"),
    ("geometry_utils.js", 4, "read, not exercised by the harness (no lazy_globals! interface): compute only, no origin, policy or secret handling"),
    ("image_decoder.js", 4, "harness-checked (every_lazy_interface_loads_the_same_under_hostile_script): compute only, no origin, policy or secret handling"),
    ("media.js", 4, "harness-checked (every_lazy_interface_loads_the_same_under_hostile_script): compute only, no origin, policy or secret handling"),
    ("media_capabilities.js", 4, "harness-checked (every_lazy_interface_loads_the_same_under_hostile_script): compute only, no origin, policy or secret handling"),
    ("network_information.js", 4, "harness-checked (every_lazy_interface_loads_the_same_under_hostile_script): compute only, no origin, policy or secret handling"),
    ("paint_worklet.js", 4, "read, not exercised by the harness (no lazy_globals! interface): compute only, no origin, policy or secret handling"),
    ("performance_observer.js", 4, "read, not exercised by the harness (no lazy_globals! interface): compute only, no origin, policy or secret handling"),
    ("pseudo_element.js", 4, "read, not exercised by the harness (no lazy_globals! interface): compute only, no origin, policy or secret handling"),
    ("typed_om.js", 4, "harness-checked (every_lazy_interface_loads_the_same_under_hostile_script): compute only, no origin, policy or secret handling"),
    ("video_decoder.js", 4, "harness-checked (every_lazy_interface_loads_the_same_under_hostile_script): compute only, no origin, policy or secret handling"),
    ("video_encoder.js", 4, "harness-checked (every_lazy_interface_loads_the_same_under_hostile_script): compute only, no origin, policy or secret handling"),
    ("video_frame.js", 4, "harness-checked (every_lazy_interface_loads_the_same_under_hostile_script): compute only, no origin, policy or secret handling"),
    ("view_transition.js", 4, "read, not exercised by the harness (no lazy_globals! interface): compute only, no origin, policy or secret handling"),
    ("webaudio.js", 4, "harness-checked (every_lazy_interface_loads_the_same_under_hostile_script): compute only, no origin, policy or secret handling"),
    ("webnn/activations.js", 4, "harness-checked (every_lazy_interface_loads_the_same_under_hostile_script): compute only, no origin, policy or secret handling"),
    ("webnn/conv.js", 4, "harness-checked (every_lazy_interface_loads_the_same_under_hostile_script): compute only, no origin, policy or secret handling"),
    ("webnn/core.js", 4, "harness-checked (every_lazy_interface_loads_the_same_under_hostile_script): compute only, no origin, policy or secret handling"),
    ("webnn/elementwise.js", 4, "harness-checked (every_lazy_interface_loads_the_same_under_hostile_script): compute only, no origin, policy or secret handling"),
    ("webnn/linear.js", 4, "harness-checked (every_lazy_interface_loads_the_same_under_hostile_script): compute only, no origin, policy or secret handling"),
    ("webnn/norm.js", 4, "harness-checked (every_lazy_interface_loads_the_same_under_hostile_script): compute only, no origin, policy or secret handling"),
    ("webnn/tensor_ops.js", 4, "harness-checked (every_lazy_interface_loads_the_same_under_hostile_script): compute only, no origin, policy or secret handling"),
    ("webvtt_cue.js", 4, "harness-checked (every_lazy_interface_loads_the_same_under_hostile_script): compute only, no origin, policy or secret handling"),
    ("webvtt_file.js", 4, "harness-checked (every_lazy_interface_loads_the_same_under_hostile_script): compute only, no origin, policy or secret handling"),
    ("worker_wire.js", 2, "harness-checked (a_crypto_key_posted_in_a_message_never_has_its_bytes_seen_by_a_replaced_function): compiled on the first Worker, channel or IndexedDB use, it walks values with live Object.keys / Array.isArray / JSON; the bytes and flags of a CryptoKey no longer pass through it (native WIRE_KEYS) but everything else a message holds still does"),
];

fn collect(dir: &Path, base: &Path, out: &mut Vec<String>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect(&path, base, out);
        } else if path.extension().is_some_and(|e| e == "js") {
            out.push(path.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/"));
        }
    }
}

/// Every embedded script of the crates, as a path relative to `pyro-webapi/src` (`../../pyro-browser/src/...` for the rest).
fn all_scripts() -> Vec<String> {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut out = Vec::new();
    collect(&src, &src, &mut out);
    for extra in ["../../pyro-browser/src/navigation.js", "../../pyro-browser/src/window/idle.js", "../../pyro-js/src/helpers.js"] {
        assert!(src.join(extra).exists(), "{extra} moved: update this inventory");
        out.push(extra.to_owned());
    }
    out.sort();
    out
}

fn read(name: &str) -> String {
    std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join(name)).unwrap()
}

/// The language globals whose capture (`const x = Global...`) at a module's first use is the flaw.
const CAPTURED: &[&str] = &[
    "Reflect", "Object", "Array", "JSON", "Promise", "Map", "Set", "WeakMap", "WeakSet", "Uint8Array", "ArrayBuffer", "DataView",
    "TextEncoder", "TextDecoder", "URL", "URLSearchParams", "Symbol", "String", "Math", "Number", "Error", "TypeError", "RangeError",
    "DOMException",
];

/// The `x = Global` captures of a script: the lines (1-based) that take a language global from the live realm into a
/// name (`const JSONC = JSON;`, `const slice = Array.prototype.slice`).
fn live_captures(source: &str) -> Vec<(usize, &'static str)> {
    let is_id = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    let mut hits = Vec::new();
    for (n, line) in source.lines().enumerate() {
        let code = line.split("//").next().unwrap_or("");
        for global in CAPTURED {
            let needle = format!("= {global}");
            let mut from = 0;
            while let Some(i) = code[from..].find(&needle) {
                let at = from + i;
                let after = code[at + needle.len()..].chars().next();
                let before = code[..at].trim_end().chars().last();
                if before.is_some_and(|c| is_id(c) || c == '}') && after.is_none_or(|c| !is_id(c)) {
                    hits.push((n + 1, *global));
                }
                from = at + needle.len();
            }
        }
    }
    hits
}

#[test]
fn every_embedded_script_is_classified_and_the_list_only_shrinks() {
    let scripts = all_scripts();
    for script in &scripts {
        let listed = NOT_CONVERTED.iter().any(|(file, _, _)| *file == script.as_str());
        let kept = EAGER.contains(&script.as_str()) || PRISTINE_PRIMITIVES.contains(&script.as_str());
        let captures = live_captures(&read(script));
        if CONVERTED.contains(&script.as_str()) {
            assert!(captures.is_empty(), "{script} is converted but captures {captures:?}");
        } else if listed {
            assert!(
                !captures.is_empty(),
                "{script} no longer captures anything from the live realm: remove it from NOT_CONVERTED (and add it to CONVERTED \
                 if it takes its language from the bundle)"
            );
        } else if !kept {
            assert!(
                captures.is_empty(),
                "{script} captures {captures:?} from the live realm at its first use, after page script: take it from the \
                 intrinsics bundle `I` (install.js `intrinsics`) and add the module to CONVERTED, or list it in NOT_CONVERTED \
                 with the reason"
            );
        }
    }
    for name in EAGER.iter().chain(PRISTINE_PRIMITIVES).chain(CONVERTED) {
        assert!(scripts.iter().any(|s| s.as_str() == *name), "{name} is listed but does not exist");
    }
    for (name, rank, why) in NOT_CONVERTED {
        assert!(scripts.iter().any(|s| s.as_str() == *name), "{name} is on NOT_CONVERTED but does not exist: remove the entry");
        assert!((1..=4).contains(rank) && !why.is_empty(), "{name}: a rank 1-4 and a reason are required");
        assert!(!CONVERTED.contains(name) && !EAGER.contains(name), "{name} is converted or eager: remove it from NOT_CONVERTED");
    }
    // A converted module leaves CONVERTED only by being deleted: moving it to the allowlist would hide it from the lint.
    assert_eq!(CONVERTED, ["subtle.js", "trusted_types.js", "bluetooth.js", "sframe.js"]);
}

/// The language globals a converted module must take from the bundle.
const GLOBALS: &[&str] = &[
    "Reflect", "Object", "Array", "JSON", "Promise", "Map", "Set", "WeakMap", "WeakSet", "Symbol", "String", "Number", "Boolean",
    "BigInt", "Math", "Date", "RegExp", "Uint8Array", "Int8Array", "Uint16Array", "Uint32Array", "Float32Array", "Float64Array",
    "ArrayBuffer", "SharedArrayBuffer", "DataView", "TextEncoder", "TextDecoder", "URL", "URLSearchParams", "Error", "TypeError",
    "RangeError", "SyntaxError", "DOMException", "Proxy", "Function", "atob", "btoa", "setTimeout", "queueMicrotask",
    "structuredClone", "globalThis", "Event", "EventTarget", "Blob", "parseInt", "parseFloat",
];

/// `source` with comments, string and template literal text and regular expression-free noise removed: what is left is
/// the code, and the code inside `${...}` of a template literal.
fn code_of(source: &str) -> String {
    #[derive(PartialEq, Clone, Copy)]
    enum State {
        Code,
        Line,
        Block,
        Single,
        Double,
        Template,
    }
    let chars: Vec<char> = source.chars().collect();
    let mut out = String::with_capacity(source.len());
    let mut state = State::Code;
    // The brace depth at each open `${` of a template, to find its end.
    let mut stack: Vec<usize> = Vec::new();
    let mut depth = 0usize;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        match state {
            State::Code => match (c, next) {
                ('/', Some('/')) => {
                    state = State::Line;
                    i += 1;
                }
                ('/', Some('*')) => {
                    state = State::Block;
                    i += 1;
                }
                ('\'', _) => state = State::Single,
                ('"', _) => state = State::Double,
                ('`', _) => state = State::Template,
                ('{', _) => {
                    depth += 1;
                    out.push(c);
                }
                ('}', _) => {
                    if stack.last() == Some(&depth) {
                        stack.pop();
                        state = State::Template;
                    } else {
                        depth = depth.saturating_sub(1);
                        out.push(c);
                    }
                }
                _ => out.push(c),
            },
            State::Line => {
                if c == '\n' {
                    state = State::Code;
                    out.push('\n');
                }
            }
            State::Block => {
                if c == '*' && next == Some('/') {
                    state = State::Code;
                    i += 1;
                }
            }
            State::Single | State::Double => {
                if c == '\\' {
                    i += 1;
                } else if (state == State::Single && c == '\'') || (state == State::Double && c == '"') {
                    state = State::Code;
                    out.push(' ');
                }
            }
            State::Template => {
                if c == '\\' {
                    i += 1;
                } else if c == '`' {
                    state = State::Code;
                    out.push(' ');
                } else if c == '$' && next == Some('{') {
                    stack.push(depth);
                    state = State::Code;
                    out.push(' ');
                    i += 1;
                }
            }
        }
        i += 1;
    }
    out
}

/// The uses of a language global in `code` that are not a property (`x.Object`) and not an object key (`Object:`).
fn global_uses(code: &str) -> Vec<(usize, String)> {
    let chars: Vec<char> = code.chars().collect();
    let is_id = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    let mut out = Vec::new();
    let mut line = 1;
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\n' {
            line += 1;
        }
        if is_id(chars[i]) && (i == 0 || !is_id(chars[i - 1])) {
            let mut j = i;
            while j < chars.len() && is_id(chars[j]) {
                j += 1;
            }
            let word: String = chars[i..j].iter().collect();
            if GLOBALS.contains(&word.as_str()) {
                let before = chars[..i].iter().rev().find(|c| !c.is_whitespace()).copied();
                let after = chars[j..].iter().find(|c| !c.is_whitespace()).copied();
                let property = before == Some('.');
                let key = after == Some(':') && matches!(before, Some('{') | Some(',') | None);
                if !property && !key {
                    out.push((line, word));
                }
            }
            i = j;
            continue;
        }
        i += 1;
    }
    out
}

/// The text of a converted module without its one `const { ... } = I;` (what it takes from the bundle).
fn without_bundle_destructuring(code: &str) -> String {
    let start = code.find("const {").expect("a converted module destructures its intrinsics");
    let end = code[start..].find("} = I;").expect("the destructuring ends in `} = I;`") + start + "} = I;".len();
    format!("{}{}", &code[..start], &code[end..])
}

/// The names a converted module takes from the bundle.
fn bundle_names(code: &str) -> Vec<String> {
    let start = code.find("const {").unwrap() + "const {".len();
    let end = code[start..].find("} = I;").unwrap() + start;
    code[start..end]
        .split(',')
        .map(|part| part.split(':').next().unwrap().trim().to_owned())
        .filter(|name| !name.is_empty())
        .collect()
}

#[test]
fn converted_modules_name_no_language_global_outside_the_bundle() {
    for name in CONVERTED {
        let code = code_of(&read(name));
        let rest = without_bundle_destructuring(&code);
        let uses = global_uses(&rest);
        assert!(uses.is_empty(), "{name} reads the live realm: {uses:?} (take it from the intrinsics bundle `I`)");
        // `globalThis`'s own property read at load time is the bundle's `global`, never the identifier.
        for risky in [".includes(", ".indexOf(", ".push(", ".map(", ".filter(", ".some(", ".split(", ".trim(", ".slice(", ".toLowerCase("] {
            // (`...map(x)` is a spread of a local function's result, not a method.)
            let method = rest.match_indices(risky).any(|(at, _)| !rest[..at].ends_with('.'));
            assert!(!method, "{name} calls a page-replaceable method {risky} on a value");
        }
    }
}

#[test]
fn every_name_a_converted_module_takes_from_the_bundle_is_in_the_bundle() {
    let install = read("install.js");
    let start = install.find("const intrinsics = (() => {").expect("the bundle");
    let bundle = &install[start..start + install[start..].find("})();").unwrap()];
    for name in CONVERTED {
        for key in bundle_names(&read(name)) {
            let needle_a = format!("{key}:");
            let needle_b = format!(" {key},");
            let needle_c = format!("\n      {key},");
            assert!(
                bundle.contains(&needle_a) || bundle.contains(&needle_b) || bundle.contains(&needle_c),
                "{name} takes `{key}` from the bundle, which does not have it"
            );
        }
    }
}

// ----- behaviour: hostile page script first, then the module's first use ---------------------------------------

thread_local! {
    static ENGINE: std::rc::Rc<pyro_js::Engine> = std::rc::Rc::new(pyro_js::Engine::new().unwrap());
}

/// The one engine of this test's thread (a thread owns at most one): each scenario's realms are made in it.
fn engine() -> std::rc::Rc<pyro_js::Engine> {
    ENGINE.with(|e| e.clone())
}

/// A realm nobody touched; scenarios take the typed array constructor from `__U8` (a page that replaced the global
/// `Uint8Array` must not be able to break the scenario's own data).
fn clean(url: &str) -> Env {
    let env = Env::with_engine(url, engine());
    env.eval("globalThis.__U8 = Uint8Array; 'ok'");
    env
}

/// A realm whose page script ran the spy/liar prelude (and `extra`) before anything used the module.
fn hostile(url: &str, extra: &str) -> Env {
    let env = clean(url);
    env.eval(PRELUDE);
    env.eval(extra);
    env
}

/// Runs the async function body `body` (returning a string) and returns what it resolved to.
fn run(env: &Env, body: &str) -> String {
    env.eval(&format!(
        r#"globalThis.__state = 'pending';
        (async () => {{ {body} }})().then((v) => {{ globalThis.__state = String(v); }}, (e) => {{ globalThis.__state = 'ERROR ' + e.name + ': ' + e.message; }});"#
    ));
    env.until("__state !== 'pending'");
    env.eval("__state")
}

/// Every Web Crypto decision a page can observe, as one string.
const SUBTLE_DECISIONS: &str = r#"
  const subtle = crypto.subtle;
  const out = [];
  const t = async (label, p) => { try { await p; out.push(label + ':ok'); } catch (e) { out.push(label + ':' + e.name); } };
  const iv = new __U8(12), iv16 = new __U8(16), data = new __U8([1, 2, 3, 4, 5]);
  const key = await subtle.generateKey({ name: 'AES-GCM', length: 128 }, false, ['encrypt']);
  out.push('key:' + key.type + '/' + key.extractable + '/' + key.usages.join() + '/' + JSON.stringify(key.algorithm));
  await t('export-nonextractable', subtle.exportKey('raw', key));
  await t('export-nonextractable-jwk', subtle.exportKey('jwk', key));
  await t('decrypt-without-usage', subtle.decrypt({ name: 'AES-GCM', iv }, key, data));
  await t('encrypt-wrong-algorithm', subtle.encrypt({ name: 'AES-CBC', iv: iv16 }, key, data));
  await t('encrypt', subtle.encrypt({ name: 'AES-GCM', iv }, key, data));
  await t('empty-usages', subtle.generateKey({ name: 'AES-GCM', length: 128 }, true, []));
  await t('bad-usage', subtle.generateKey({ name: 'AES-GCM', length: 128 }, true, ['sign']));
  const ext = await subtle.generateKey({ name: 'AES-GCM', length: 128 }, true, ['encrypt', 'decrypt', 'wrapKey', 'unwrapKey']);
  await t('export-extractable', subtle.exportKey('raw', ext));
  const ec = await subtle.generateKey({ name: 'ECDSA', namedCurve: 'P-256' }, false, ['sign', 'verify']);
  out.push('pair:' + ec.privateKey.extractable + '/' + ec.publicKey.extractable + '/' + ec.privateKey.usages.join() + '/' + ec.publicKey.usages.join());
  await t('export-private', subtle.exportKey('pkcs8', ec.privateKey));
  await t('export-private-jwk', subtle.exportKey('jwk', ec.privateKey));
  await t('export-public', subtle.exportKey('raw', ec.publicKey));
  await t('sign-with-public', subtle.sign({ name: 'ECDSA', hash: 'SHA-256' }, ec.publicKey, data));
  await t('verify-with-private', subtle.verify({ name: 'ECDSA', hash: 'SHA-256' }, ec.privateKey, data, data));
  const signature = await subtle.sign({ name: 'ECDSA', hash: 'SHA-256' }, ec.privateKey, data);
  out.push('verify:' + (await subtle.verify({ name: 'ECDSA', hash: 'SHA-256' }, ec.publicKey, signature, data)));
  out.push('verify-bad:' + (await subtle.verify({ name: 'ECDSA', hash: 'SHA-256' }, ec.publicKey, signature, new __U8([9]))));
  const ed = await subtle.generateKey('Ed25519', false, ['sign', 'verify']);
  await t('export-ed-private', subtle.exportKey('pkcs8', ed.privateKey));
  const password = await subtle.importKey('raw', new __U8([112, 119]), 'PBKDF2', false, ['deriveBits', 'deriveKey']);
  const pbkdf2 = { name: 'PBKDF2', hash: 'SHA-256', salt: new __U8(8), iterations: 1000 };
  await t('password-export', subtle.exportKey('raw', password));
  await t('password-extractable', subtle.importKey('raw', new __U8([1]), 'PBKDF2', true, ['deriveBits']));
  const derived = await subtle.deriveKey(pbkdf2, password, { name: 'AES-GCM', length: 128 }, false, ['encrypt', 'decrypt']);
  await t('derived-export', subtle.exportKey('raw', derived));
  const sealed = await subtle.encrypt({ name: 'AES-GCM', iv }, derived, data);
  out.push('derived-roundtrip:' + new __U8(await subtle.decrypt({ name: 'AES-GCM', iv }, derived, sealed)).join());
  const kek = await subtle.generateKey({ name: 'AES-KW', length: 128 }, false, ['wrapKey', 'unwrapKey']);
  const wrapped = await subtle.wrapKey('raw', ext, kek, 'AES-KW');
  const unwrapped = await subtle.unwrapKey('raw', wrapped, kek, 'AES-KW', { name: 'AES-GCM' }, false, ['encrypt', 'decrypt']);
  await t('unwrapped-export', subtle.exportKey('raw', unwrapped));
  out.push('unwrapped:' + unwrapped.extractable + '/' + (new __U8(await subtle.encrypt({ name: 'AES-GCM', iv }, unwrapped, data))).length);
  const wrapper = await subtle.generateKey({ name: 'AES-GCM', length: 128 }, false, ['wrapKey', 'unwrapKey']);
  const wrappedJwk = await subtle.wrapKey('jwk', ext, wrapper, { name: 'AES-GCM', iv });
  const fromJwk = await subtle.unwrapKey('jwk', wrappedJwk, wrapper, { name: 'AES-GCM', iv }, { name: 'AES-GCM' }, false, ['encrypt']);
  await t('unwrapped-jwk-export', subtle.exportKey('raw', fromJwk));
  out.push('unwrapped-jwk:' + fromJwk.extractable + '/' + fromJwk.usages.join());
  await t('wrap-nonextractable', subtle.wrapKey('raw', key, kek, 'AES-KW'));
  const hmac = await subtle.importKey('raw', new __U8(16), { name: 'HMAC', hash: 'SHA-256' }, false, ['sign', 'verify']);
  out.push('hmac:' + new __U8(await subtle.sign('HMAC', hmac, data)).length);
  await t('forged-key-prototype', subtle.exportKey('raw', Object.create(CryptoKey.prototype)));
  await t('forged-key-fields', subtle.exportKey('raw', { type: 'secret', extractable: true, algorithm: { name: 'AES-GCM' }, usages: ['encrypt'] }));
  await t('forged-key-clone', subtle.exportKey('raw', structuredClone({ k: derived }).k));
  out.push('constructor:' + (() => { try { new CryptoKey(); return 'made'; } catch (e) { return e.name; } })());
  const copy = structuredClone(derived);
  await t('clone-export', subtle.exportKey('raw', copy));
  out.push('clone:' + copy.extractable + '/' + copy.type);
  return out.join('|');
"#;

#[test]
fn web_crypto_decisions_are_the_same_in_a_hostile_realm() {
    let baseline = clean("https://crypto.test/");
    let expected = run(&baseline, SUBTLE_DECISIONS);
    assert!(!expected.starts_with("ERROR"), "{expected}");
    // The decisions that matter, in the realm nobody touched.
    for needle in [
        "export-nonextractable:InvalidAccessError",
        "export-nonextractable-jwk:InvalidAccessError",
        "decrypt-without-usage:InvalidAccessError",
        "export-extractable:ok",
        "export-private:InvalidAccessError",
        "export-public:ok",
        "sign-with-public:InvalidAccessError",
        "verify-with-private:InvalidAccessError",
        "export-ed-private:InvalidAccessError",
        "derived-export:InvalidAccessError",
        "unwrapped-export:InvalidAccessError",
        "unwrapped-jwk-export:InvalidAccessError",
        "wrap-nonextractable:InvalidAccessError",
        "clone-export:InvalidAccessError",
        "forged-key-prototype:TypeError",
        "forged-key-fields:TypeError",
        "forged-key-clone:InvalidAccessError",
        "constructor:TypeError",
        "verify:true",
        "verify-bad:false",
        "unwrapped:false/",
        "clone:false/secret",
    ] {
        assert!(expected.contains(needle), "{needle} not in {expected}");
    }
    let env = hostile("https://crypto.test/", "");
    assert_eq!(run(&env, SUBTLE_DECISIONS), expected, "spies must change nothing");
    // A page that rewrote the lookups first: the module is made by the scenario's first use, after them.
    let liar = hostile("https://crypto.test/", LIAR);
    assert_eq!(run(&liar, SUBTLE_DECISIONS), expected, "a page that rewrote the lookups got a different decision");
}

/// What the spies noted that holds bytes (as lower-case hex) or text, read with functions captured before they were set.
const NOTE_HELPERS: &str = r#"
  const RealU8 = __real.U8, RealAB = __real.AB, rawApply = __real.apply, rawPush = __real.push, isView = __real.isView;
  const hex = (bytes) => { let s = ''; for (let i = 0; i < bytes.length; i++) s += (bytes[i] < 16 ? '0' : '') + bytes[i].toString(16); return s; };
  const unhex = (text) => { const out = new RealU8(text.length / 2); for (let i = 0; i < out.length; i++) out[i] = parseInt(text.substr(i * 2, 2), 16); return out; };
  const bytesOf = (v) => {
    try {
      if (v instanceof RealAB) return new RealU8(v);
      if (isView(v)) return new RealU8(v.buffer, v.byteOffset, v.byteLength);
    } catch (e) {}
    return null;
  };
  // The text of every value the spies noted: a buffer or view as hex, a string, the items of an array of those.
  const noted = () => {
    __real.state.mute = true;
    try {
      const texts = [];
      const seen = globalThis.__seen;
      for (let i = 0; i < seen.length; i++) {
        const v = seen[i];
        const b = bytesOf(v);
        if (b) rawApply(rawPush, texts, [hex(b)]);
        else if (typeof v === 'string') rawApply(rawPush, texts, [v]);
        else if (__real.isArray(v)) {
          for (let j = 0; j < v.length; j++) {
            const e = v[j], eb = bytesOf(e);
            if (eb) rawApply(rawPush, texts, [hex(eb)]);
            else if (typeof e === 'string') rawApply(rawPush, texts, [e]);
          }
        }
      }
      return texts;
    } finally {
      __real.state.mute = false;
    }
  };
  const clearNotes = () => { globalThis.__seen.length = 0; };
  const isHex = (t) => { for (let i = 0; i < t.length; i++) { const c = t.charCodeAt(i); if (!((c >= 48 && c <= 57) || (c >= 97 && c <= 102))) return false; } return t.length > 0 && t.length % 2 === 0; };
"#;

#[test]
fn web_crypto_key_bytes_are_never_handed_to_a_replaced_function() {
    let env = hostile("https://crypto.test/", "");
    let body = format!(
        r#"{NOTE_HELPERS}
        const subtle = crypto.subtle;
        const leaks = [];
        const iv = new RealU8(12), iv16 = new RealU8(16), data = new RealU8([1, 2, 3, 4, 5]);
        const pbkdf2 = {{ name: 'PBKDF2', hash: 'SHA-256', salt: new RealU8(8), iterations: 1000 }};
        const password = await subtle.importKey('raw', new RealU8([112, 119]), 'PBKDF2', false, ['deriveBits', 'deriveKey']);

        // 1. A key derived into a key that is not extractable: its bytes are the bits a caller could have asked for
        //    instead, which the test asks for first (that call may show them) and then forgets.
        const secret = hex(new RealU8(await subtle.deriveBits(pbkdf2, password, 256)));
        clearNotes();
        const derived = await subtle.deriveKey(pbkdf2, password, {{ name: 'AES-GCM', length: 256 }}, false, ['encrypt', 'decrypt']);
        const sealed = await subtle.encrypt({{ name: 'AES-GCM', iv }}, derived, data);
        await subtle.decrypt({{ name: 'AES-GCM', iv }}, derived, sealed);
        let texts = noted();
        for (let i = 0; i < texts.length; i++) if (texts[i].indexOf(secret) !== -1) leaks.push('deriveKey');

        // 2. Keys generated in the realm: their bytes are unknown to the page, so look for them by what they do. Every
        //    noted buffer of a plausible size is imported as the same kind of key and made to encrypt (or sign) the same
        //    data; the generated key's own result is the fingerprint.
        clearNotes();
        const aes = await subtle.generateKey({{ name: 'AES-CBC', length: 192 }}, false, ['encrypt', 'decrypt']);
        const aesFingerprint = hex(new RealU8(await subtle.encrypt({{ name: 'AES-CBC', iv: iv16 }}, aes, data)));
        const hmac = await subtle.generateKey({{ name: 'HMAC', hash: 'SHA-256', length: 200 }}, false, ['sign']);
        const hmacFingerprint = hex(new RealU8(await subtle.sign('HMAC', hmac, data)));
        const pair = await subtle.generateKey({{ name: 'ECDSA', namedCurve: 'P-256' }}, false, ['sign', 'verify']);
        const edwards = await subtle.generateKey('Ed25519', false, ['sign']);
        const edwardsFingerprint = hex(new RealU8(await subtle.sign('Ed25519', edwards.privateKey, data)));
        texts = noted();
        for (let i = 0; i < texts.length; i++) {{
          const t = texts[i];
          if (!isHex(t) || t.length < 32 || t.length > 400) continue;
          const bytes = unhex(t);
          if (t.length === 48) {{
            try {{
              const k = await subtle.importKey('raw', bytes, 'AES-CBC', false, ['encrypt']);
              if (hex(new RealU8(await subtle.encrypt({{ name: 'AES-CBC', iv: iv16 }}, k, data))) === aesFingerprint) leaks.push('generated AES key');
            }} catch (e) {{}}
          }}
          if (t.length === 50) {{
            try {{
              const k = await subtle.importKey('raw', bytes, {{ name: 'HMAC', hash: 'SHA-256', length: 200 }}, false, ['sign']);
              if (hex(new RealU8(await subtle.sign('HMAC', k, data))) === hmacFingerprint) leaks.push('generated HMAC key');
            }} catch (e) {{}}
          }}
          if (t.length >= 100) {{
            try {{
              const k = await subtle.importKey('pkcs8', bytes, {{ name: 'ECDSA', namedCurve: 'P-256' }}, false, ['sign']);
              const signature = await subtle.sign({{ name: 'ECDSA', hash: 'SHA-256' }}, k, data);
              if (await subtle.verify({{ name: 'ECDSA', hash: 'SHA-256' }}, pair.publicKey, signature, data)) leaks.push('generated ECDSA key');
            }} catch (e) {{}}
          }}
          if (t.length === 64) {{
            try {{
              const k = await subtle.importKey('pkcs8', unhex('302e020100300506032b657004220420' + t), 'Ed25519', false, ['sign']);
              if (hex(new RealU8(await subtle.sign('Ed25519', k, data))) === edwardsFingerprint) leaks.push('generated Ed25519 key');
            }} catch (e) {{}}
          }}
        }}

        // 3. Key agreement: the shared secret of two X25519 keys (RFC 7748 6.1) into a key that is not extractable.
        clearNotes();
        const alicePrivate = await subtle.importKey('pkcs8', unhex('302e020100300506032b656e04220420' + '77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a'), 'X25519', false, ['deriveKey', 'deriveBits']);
        const bobPublic = await subtle.importKey('raw', unhex('de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f'), 'X25519', true, []);
        const agreed = await subtle.deriveKey({{ name: 'X25519', public: bobPublic }}, alicePrivate, {{ name: 'AES-GCM', length: 256 }}, false, ['encrypt']);
        await subtle.encrypt({{ name: 'AES-GCM', iv }}, agreed, data);
        texts = noted();
        for (let i = 0; i < texts.length; i++) if (texts[i].indexOf('4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742') !== -1) leaks.push('X25519 shared secret');

        // 4. Unwrapping a key that is not extractable (RFC 3394 4.1: the test never holds the wrapped key's bytes).
        clearNotes();
        const kek = await subtle.importKey('raw', unhex('000102030405060708090a0b0c0d0e0f'), 'AES-KW', false, ['unwrapKey']);
        const unwrapped = await subtle.unwrapKey('raw', unhex('1fa68b0a8112b447aef34bd8fb5a7b829d3e862371d2cfe5'), kek, 'AES-KW', {{ name: 'AES-GCM' }}, false, ['encrypt']);
        await subtle.encrypt({{ name: 'AES-GCM', iv }}, unwrapped, data);
        texts = noted();
        for (let i = 0; i < texts.length; i++) if (texts[i].indexOf('00112233445566778899aabbccddeeff') !== -1) leaks.push('unwrapped raw key');

        // 5. Unwrapping a JSON Web Key (the plaintext is JSON text holding the key): neither the text nor its `k`.
        const jwkText = '{{"kty":"oct","k":"ESIzRFVmd4iZqrvM3e7_AA","alg":"A128GCM","ext":true,"key_ops":["encrypt"]}}';
        const wrapping = await subtle.importKey('raw', unhex('000102030405060708090a0b0c0d0e0f'), 'AES-GCM', false, ['encrypt', 'decrypt', 'unwrapKey']);
        const wrappedJwk = await subtle.encrypt({{ name: 'AES-GCM', iv }}, wrapping, new TextEncoder().encode(jwkText));
        clearNotes();
        const fromJwk = await subtle.unwrapKey('jwk', wrappedJwk, wrapping, {{ name: 'AES-GCM', iv }}, {{ name: 'AES-GCM' }}, false, ['encrypt']);
        await subtle.encrypt({{ name: 'AES-GCM', iv }}, fromJwk, data);
        texts = noted();
        for (let i = 0; i < texts.length; i++) {{
          if (texts[i].indexOf('ESIzRFVmd4iZqrvM3e7_AA') !== -1 || texts[i].indexOf('112233445566778899aabbccddeeff00') !== -1) leaks.push('unwrapped jwk k');
        }}
        return 'leaks=[' + leaks.join(',') + ']';"#
    );
    assert_eq!(run(&env, &body), "leaks=[]");
}

/// A CryptoKey posted through a MessageChannel (the wire of worker_wire.js: compiled on the first message, after the
/// page replaced `Object.keys`, `Array.isArray`, `JSON`...): its bytes travel in the message's native list, so none of
/// the replaced functions is handed them, and the receiver's key is the same non-extractable key.
#[test]
fn a_crypto_key_posted_in_a_message_never_has_its_bytes_seen_by_a_replaced_function() {
    let env = hostile("https://crypto.test/", "");
    let body = format!(
        r#"{NOTE_HELPERS}
        const subtle = crypto.subtle;
        const iv = new RealU8(12), data = new RealU8([1, 2, 3, 4, 5]);
        const pbkdf2 = {{ name: 'PBKDF2', hash: 'SHA-256', salt: new RealU8(8), iterations: 1000 }};
        const password = await subtle.importKey('raw', new RealU8([112, 119]), 'PBKDF2', false, ['deriveBits', 'deriveKey']);
        const secret = hex(new RealU8(await subtle.deriveBits(pbkdf2, password, 256)));
        const derived = await subtle.deriveKey(pbkdf2, password, {{ name: 'AES-GCM', length: 256 }}, false, ['encrypt', 'decrypt']);
        const sealed = await subtle.encrypt({{ name: 'AES-GCM', iv }}, derived, data);
        clearNotes();
        const {{ port1, port2 }} = new MessageChannel();
        const received = await new Promise((resolve) => {{ port2.onmessage = (e) => resolve(e.data); port1.postMessage({{ key: derived, list: [derived] }}); }});
        const key = received.key;
        const opened = new RealU8(await subtle.decrypt({{ name: 'AES-GCM', iv }}, key, sealed)).join();
        let exported = 'none';
        try {{ await subtle.exportKey('raw', key); exported = 'EXPORTED'; }} catch (e) {{ exported = e.name; }}
        const texts = noted();
        let leaks = 0;
        for (let i = 0; i < texts.length; i++) if (texts[i].indexOf(secret) !== -1) leaks++;
        return [opened, key.type, key.extractable, key.usages.join(), JSON.stringify(key.algorithm), exported, received.list[0] === received.key ? 'same' : 'distinct', 'leaks=' + leaks].join('|');"#
    );
    assert_eq!(
        run(&env, &body),
        "1,2,3,4,5|secret|false|encrypt,decrypt|{\"name\":\"AES-GCM\",\"length\":256}|InvalidAccessError|same|leaks=0"
    );
}

/// An RTCPeerConnection certificate is signed with a private key made when it is generated; a hex text of the scalar once
/// went through `split` and `parseInt` of the realm. The only 64-digit hex values replaced functions are handed are public
/// (the certificate's fingerprint), never the scalar.
#[test]
fn a_certificates_private_key_is_never_handed_to_a_replaced_function() {
    let env = hostile("https://rtc.test/", "");
    let body = format!(
        r#"{NOTE_HELPERS}
        clearNotes();
        const cert = await RTCPeerConnection.generateCertificate({{ name: 'ECDSA', namedCurve: 'P-256' }});
        const fingerprints = [];
        const listed = cert.getFingerprints();
        for (let i = 0; i < listed.length; i++) fingerprints.push(listed[i].value.split(':').join('').toLowerCase());
        const pc = new RTCPeerConnection({{ certificates: [cert] }});
        await pc.createOffer();
        pc.close();
        const texts = noted();
        let foreign = 0;
        for (let i = 0; i < texts.length; i++) if (texts[i].length === 64 && isHex(texts[i]) && fingerprints.indexOf(texts[i]) === -1) foreign++;
        return 'fingerprints=' + fingerprints.length + ' other-64-digit-hex=' + foreign;"#
    );
    assert_eq!(run(&env, &body), "fingerprints=1 other-64-digit-hex=0");
}

/// The interface names a module adds to the window (`lazy_globals!` of the sources).
fn lazy_interface_names() -> Vec<String> {
    let mut names = Vec::new();
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    fn walk(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }
    walk(&src, &mut files);
    for file in files {
        let text = std::fs::read_to_string(&file).unwrap();
        let mut rest = text.as_str();
        while let Some(at) = rest.find("lazy_globals!(") {
            rest = &rest[at + "lazy_globals!(".len()..];
            let end = rest.find(");").unwrap_or(rest.len());
            for part in rest[..end].split('"').skip(1).step_by(2) {
                if part.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && !names.contains(&part.to_owned()) {
                    names.push(part.to_owned());
                }
            }
        }
    }
    names.sort();
    names
}

/// Interfaces that do not load, or load with another shape, once the page replaced the lookups they build themselves with:
/// each is made of the page's own functions and fails or differs only for a page that broke them (no origin, policy or
/// secret passes through them: see the module's entry above). The list can only shrink.
const SHAPE_DIFFERS: &[&str] = &[
    "Animation", "AnimationEffect", "AnimationPlaybackEvent", "AnimationTimeline", "CSSAnimation", "CSSTransition", "DOMMatrix",
    "DocumentTimeline", "KeyframeEffect", "ML", "MLContext", "MLGraph", "MLGraphBuilder", "MLOperand", "MLTensor", "MediaError",
    "ScrollTimeline", "ShadowAnimation", "TimelineTrigger", "ViewTimeline", "WebKitCSSMatrix", "WorkletAnimation",
];

/// Every interface a lazy module adds to the window is made here by its first read, after hostile page script (the
/// spies and the liar) ran, and its shape (the names on its prototype) is compared with a realm nobody touched. A module
/// whose interface differs is listed in `SHAPE_DIFFERS`; one that no longer differs must leave it.
#[test]
fn every_lazy_interface_loads_the_same_under_hostile_script() {
    const SIG: &str = r#"
      const own = Object.getOwnPropertyNames, apply = Reflect.apply, sort = Array.prototype.sort, join = Array.prototype.join;
      globalThis.__sig = (n) => {
        try {
          const v = globalThis[n], p = v && v.prototype;
          return typeof v + ':' + (p ? apply(join, apply(sort, own(p), []), [',']) : '');
        } catch (e) { return 'threw ' + e.name; }
      };
      'ok'"#;
    let names = lazy_interface_names();
    assert!(names.len() > 150, "the scan of lazy_globals! found {} names", names.len());
    let baseline = clean("https://shape.test/");
    baseline.eval(SIG);
    let hostile_realm = Env::with_engine("https://shape.test/", engine());
    hostile_realm.eval(SIG);
    hostile_realm.eval(PRELUDE);
    hostile_realm.eval(LIAR);
    let mut differing = Vec::new();
    for name in &names {
        let probe = format!("__sig({name:?})");
        if baseline.eval(&probe) != hostile_realm.eval(&probe) {
            differing.push(name.as_str());
        }
    }
    differing.sort();
    assert_eq!(differing, SHAPE_DIFFERS, "an interface's shape changed under hostile script (or one on the list no longer does: remove it)");
}

// Trusted Types: the same scenario in a realm nobody touched and in one a page rewrote first.

const TT_SCENARIO: &str = r#"
  const out = [];
  const outcome = (f) => { try { return 'ok:' + String(f()); } catch (e) { return e.name; } };
  const div = document.createElement('div');
  out.push('plain-innerHTML:' + outcome(() => { div.innerHTML = '<b>x</b>'; return div.innerHTML; }));
  out.push('plain-insertAdjacentHTML:' + outcome(() => { div.insertAdjacentHTML('beforeend', '<i>x</i>'); return div.innerHTML; }));
  out.push('plain-attribute:' + outcome(() => { div.setAttribute('onclick', 'void 0'); return div.getAttribute('onclick'); }));
  out.push('plain-outerHTML:' + outcome(() => { const p = document.createElement('p'); document.body.appendChild(p); p.outerHTML = '<span>x</span>'; return 'set'; }));
  const policy = trustedTypes.createPolicy('page', { createHTML: (s) => 'T' + s, createScript: (s) => s, createScriptURL: (s) => s });
  const html = policy.createHTML('<i>y</i>');
  out.push('trusted-innerHTML:' + outcome(() => { div.innerHTML = html; return div.innerHTML; }));
  out.push('brands:' + [trustedTypes.isHTML(html), trustedTypes.isHTML('<b>'), trustedTypes.isHTML({}), trustedTypes.isScript(html),
    trustedTypes.isScriptURL(html), trustedTypes.isHTML(policy.createScript('x')), trustedTypes.isScript(policy.createScript('x'))].join());
  out.push('forged-prototype:' + outcome(() => { div.innerHTML = Object.create(TrustedHTML.prototype); }));
  out.push('forged-text:' + outcome(() => { div.innerHTML = { toString() { return '<u>'; } }; }));
  out.push('forged-brand-object:' + outcome(() => { div.innerHTML = { kind: TrustedHTML, value: '<u>' }; }));
  out.push('wrong-kind:' + outcome(() => { div.innerHTML = policy.createScript('<u>'); }));
  out.push('text:' + outcome(() => String(html) + '|' + JSON.stringify(html) + '|' + Object.prototype.toString.call(html)));
  out.push('illegal-constructor:' + outcome(() => new TrustedHTML()));
  out.push('illegal-receiver:' + outcome(() => TrustedHTML.prototype.toString.call({})));
  out.push('types:' + [trustedTypes.getAttributeType('img', 'onerror'), trustedTypes.getAttributeType('IFRAME', 'SRCDOC'),
    String(trustedTypes.getPropertyType('div', 'innerHTML')), trustedTypes.getPropertyType('script', 'src')].join());
  out.push('literal:' + outcome(() => String(TrustedHTML.fromLiteral`<q>`)));
  out.push('literal-forged:' + outcome(() => String(TrustedHTML.fromLiteral(['<q>']))));
  out.push('eval:' + outcome(() => eval('1 + 1')));
  out.push('function:' + outcome(() => new Function('return 2')()));
  out.push('eval-trusted:' + outcome(() => eval(policy.createScript('3 + 4'))));
  return out.join('|');
"#;

fn trusted_types_env(policy: &str, hostile_first: bool) -> Env {
    let env = if hostile_first { hostile("https://tt.test/", "") } else { clean("https://tt.test/") };
    env.page.dom.borrow_mut().set_trusted_types_policies(env.page.document(), policy, "").unwrap();
    env
}

/// A page rewriting the lookups the module used to decide with, to answers that would accept a string.
const LIAR: &str = r#"
  const realGet = WeakMap.prototype.get;
  WeakMap.prototype.get = function (k) { return typeof k === 'string' ? { kind: globalThis.TrustedHTML, value: k } : realGet.call(this, k); };
  WeakMap.prototype.has = function () { return true; };
  Array.prototype.includes = function () { return false; };
  Array.prototype.indexOf = function () { return -1; };
  Array.prototype.some = function () { return true; };
  Array.prototype.every = function () { return true; };
  Array.prototype.filter = function () { return []; };
  Array.prototype.map = function () { return []; };
  Array.prototype.find = function () { return undefined; };
  String.prototype.split = function () { return []; };
  String.prototype.trim = function () { return ''; };
  String.prototype.toLowerCase = function () { return 'x'; };
  String.prototype.slice = function () { return ''; };
  Map.prototype.get = function () { return undefined; };
  Map.prototype.has = function () { return false; };
  Map.prototype.set = function () { return this; };
  Object.keys = function () { return []; };
  Object.isFrozen = function () { return true; };
  Array.isArray = function () { return true; };
  Reflect.construct = function () { return {}; };
  Reflect.apply = function () { return undefined; };
  Promise.resolve = function () { return undefined; };
  Promise.reject = function () { return undefined; };
  Uint8Array.prototype.slice = function () { return new Uint8Array(0); };
  ArrayBuffer.prototype.slice = function () { return new ArrayBuffer(0); };
  JSON.parse = function () { return {}; };
"#;

/// Lies about iteration too: for the scenarios that iterate nothing of the page's own.
const LIAR_ITERATION: &str = "Array.prototype[Symbol.iterator] = function* () {};";

#[test]
fn trusted_types_verdicts_are_the_same_in_a_hostile_realm() {
    let policy = "require-trusted-types-for 'script'";
    let baseline = trusted_types_env(policy, false);
    let expected = run(&baseline, TT_SCENARIO);
    for needle in [
        "plain-innerHTML:TypeError",
        "plain-insertAdjacentHTML:TypeError",
        "plain-attribute:TypeError",
        "trusted-innerHTML:ok:T<i>y</i>",
        "brands:true,false,false,false,false,false,true",
        "forged-prototype:TypeError",
        "forged-text:TypeError",
        "forged-brand-object:TypeError",
        "wrong-kind:TypeError",
        "illegal-constructor:TypeError",
        "illegal-receiver:TypeError",
        "literal:ok:<q>",
    ] {
        assert!(expected.contains(needle), "{needle} not in {expected}");
    }
    let hostile_realm = trusted_types_env(policy, true);
    assert_eq!(run(&hostile_realm, TT_SCENARIO), expected, "spies must change nothing");
    // The liar's lookups are installed after the spies; the module is made by the scenario's first use, after them.
    let liar = trusted_types_env(policy, true);
    liar.eval(LIAR);
    liar.eval(LIAR_ITERATION);
    assert_eq!(run(&liar, TT_SCENARIO), expected, "a page that rewrote the lookups got a different verdict");
}

const TT_POLICY_NAMES: &str = r#"
  const out = [];
  const outcome = (f) => { try { return 'ok:' + String(f()); } catch (e) { return e.name; } };
  out.push('unlisted:' + outcome(() => { trustedTypes.createPolicy('c', {}); return 'made'; }));
  out.push('listed:' + outcome(() => { trustedTypes.createPolicy('a', {}); return 'made'; }));
  out.push('duplicate:' + outcome(() => { trustedTypes.createPolicy('a', {}); return 'made'; }));
  out.push('wildcard-name:' + outcome(() => { trustedTypes.createPolicy('b', {}); return 'made'; }));
  out.push('default:' + outcome(() => { trustedTypes.createPolicy('default', {}); return 'made'; }));
  out.push('default-names:' + [trustedTypes.defaultPolicy === null].join());
  return out.join('|');
"#;

#[test]
fn trusted_types_policy_names_are_checked_the_same_in_a_hostile_realm() {
    let policy = "trusted-types a b; require-trusted-types-for 'script'";
    let baseline = trusted_types_env(policy, false);
    let expected = run(&baseline, TT_POLICY_NAMES);
    for needle in ["unlisted:TypeError", "listed:ok:made", "duplicate:TypeError", "wildcard-name:ok:made", "default:TypeError"] {
        assert!(expected.contains(needle), "{needle} not in {expected}");
    }
    let liar = trusted_types_env(policy, true);
    liar.eval(LIAR);
    liar.eval(LIAR_ITERATION);
    liar.eval("Array.prototype.includes = function () { return true; }; Array.prototype.some = function () { return true; };");
    assert_eq!(run(&liar, TT_POLICY_NAMES), expected);
}

#[test]
fn a_realm_without_trusted_types_policies_accepts_strings_with_or_without_a_hostile_page() {
    let baseline = clean("https://tt.test/");
    let hostile_realm = hostile("https://tt.test/", "");
    let scenario = "const d = document.createElement('div'); d.innerHTML = '<b>x</b>'; return d.innerHTML + '|' + trustedTypes.isHTML('a') + '|' + trustedTypes.createPolicy('free', {createHTML: s => s}).createHTML('q');";
    assert_eq!(run(&hostile_realm, scenario), run(&baseline, scenario));
}
