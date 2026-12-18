//! Trusted Types: `trustedTypes` (`TrustedTypePolicyFactory`), `TrustedTypePolicy` and the
//! `TrustedHTML` / `TrustedScript` / `TrustedScriptURL` values, made in JS (trusted_types.js) on a
//! realm's first use, on windows and workers. The document's CSP (headers, report-only headers
//! and `<meta>`; here the Trusted Types directives, the fetch directives are `crate::csp`'s,
//! which fires its violations through this module's `dispatchViolation`): `trusted-types` limits
//! policy names, `require-trusted-types-for 'script'` makes
//! the HTML and script sinks take Trusted Types values ([`compliant_string`]); a violation fires
//! `securitypolicyviolation` (SecurityPolicyViolationEvent) at the document, and blocks only
//! under an enforced policy.

use std::rc::Rc;

use pyro_js::{JsError, JsResult, Object, Scope, Value};

use crate::page::PageDom;

use crate::lazy_module::LazyModule;
use crate::sanitizer_options::{ParseMode, ParserOptions};

pub(crate) static MODULE: LazyModule = LazyModule {
    key: "lpTrustedTypes",
    source: include_str!("trusted_types.js"),
    url: "pyro://internal/trusted_types.js",
    natives: Some(natives),
};

// Engine-private properties are traced with their host object, including when
// the document that created it has gone. A retained policy holds its creation
// realm's callback; retained parse inputs hold only their immutable payload.
struct TrustedValue;
impl pyro_js::JsClass for TrustedValue {
    const NAME: &'static str = "TrustedValue";
    type Data = Option<ParserOptions>;
    type Parent = pyro_js::NoParent;
    fn define(def: &mut pyro_js::ClassDef<Self>) {
        def.not_exposed();
    }
}

pub(crate) fn register(engine: &pyro_js::Engine) {
    engine.register::<TrustedValue>();
}

// What a Trusted* value is, and what a policy is, lives in hidden slots of the host object `makeValue` made (not in a
// script collection the page can reach through `WeakMap.prototype.get`): a value of a kind has its text under the
// kind's key, a policy its parser-options callback, its prototype for the options it makes and its `{name, options}`.
const HTML_DATA: &str = "lpTrustedHTMLData";
const SCRIPT_DATA: &str = "lpTrustedScriptData";
const SCRIPT_URL_DATA: &str = "lpTrustedScriptURLData";
const POLICY_CALLBACK: &str = "lpTrustedParserPolicy";
const OPTIONS_PROTOTYPE: &str = "lpTrustedParserPrototype";
const POLICY_DATA: &str = "lpTrustedPolicyData";

fn wrap_value<'s>(s: &Scope<'s>, prototype: Value<'_>, slot: &'static str, value: Value<'_>) -> JsResult<Object<'s>> {
    let object = s.wrap::<TrustedValue>(None, None)?;
    object.set_prototype(prototype);
    s.set_hidden(object, slot, value)?;
    Ok(object)
}

fn wrap_parser_options<'s>(s: &Scope<'s>, proto: Value<'_>, options: ParserOptions) -> JsResult<Value<'s>> {
    let object = s.wrap::<TrustedValue>(Some(options), None)?;
    object.set_prototype(proto);
    Ok(object.value())
}

/// The Trusted Types interfaces and `trustedTypes` on a window or worker global.
pub(crate) fn define_globals<W>(def: &mut pyro_js::ClassDef<W>)
where
    W: pyro_js::JsClass,
    W::Data: crate::window::WindowHost,
{
    def.global_getter("trustedTypes", |s, w| {
        let page = crate::window::WindowHost::page(w);
        MODULE.module(s, page)?.get("trustedTypes")
    });
    crate::lazy_module::lazy_globals!(
        def,
        MODULE,
        "TrustedHTML",
        "TrustedScript",
        "TrustedScriptURL",
        "TrustedTypePolicy",
        "TrustedTypePolicyFactory",
        "SecurityPolicyViolationEvent",
    );
}

/// TrustedHTMLParserOptions is exposed only in Window realms.
pub(crate) fn define_parser_options_global<W>(def: &mut pyro_js::ClassDef<W>)
where
    W: pyro_js::JsClass,
    W::Data: crate::window::WindowHost,
{
    crate::lazy_module::lazy_globals!(def, MODULE, "TrustedHTMLParserOptions");
}

fn natives<'s>(s: &Scope<'s>) -> JsResult<Object<'s>> {
    let natives = s.object();
    natives.set_atom("windowRealm", s.boolean(!crate::worker_scope::is_worker(s)))?;
    let make_value = s.function("makeValue", |s, _this, a| {
        let key = match crate::util::dom_string(a.get(0))?.as_str() {
            "html" => HTML_DATA,
            "script" => SCRIPT_DATA,
            "scriptURL" => SCRIPT_URL_DATA,
            "policy" => POLICY_CALLBACK,
            _ => return Err(JsError::Type("Invalid Trusted Types value".into())),
        };
        let object = wrap_value(s, a.get(1), key, a.get(2))?;
        if key == POLICY_CALLBACK {
            s.set_hidden(object, OPTIONS_PROTOTYPE, a.get(3))?;
            s.set_hidden(object, POLICY_DATA, a.get(4))?;
        }
        Ok(object.value())
    })?;
    natives.set_atom("makeValue", make_value.value())?;
    // trustedText(kind, value) -> the text of a Trusted* value of that kind ("html", "script", "scriptURL"), else null.
    let text_of = s.function("trustedText", |s, _this, a| {
        let kind = match crate::util::dom_string(a.get(0))?.as_str() {
            "html" => Kind::Html,
            "script" => Kind::Script,
            "scriptURL" => Kind::ScriptUrl,
            _ => return Ok(s.null()),
        };
        Ok(match trusted_text(s, kind, a.get(1))? {
            Some(text) => s.string(&text),
            None => s.null(),
        })
    })?;
    natives.set_atom("trustedText", text_of.value())?;
    // policyData(policy) -> the `{name, options}` a policy was made with, undefined for anything else.
    let policy_data = s.function("policyData", |s, _this, a| {
        let Some(object) = a.get(0).as_object() else { return Ok(s.undefined()) };
        Ok(s.get_hidden(object, POLICY_DATA)?.unwrap_or_else(|| s.undefined()))
    })?;
    natives.set_atom("policyData", policy_data.value())?;
    // policyCreationBlocked(name, duplicate): CSP's "Should Trusted Type policy creation be blocked", with the
    // violations it reports.
    let creation = s.function("policyCreationBlocked", |s, _this, a| {
        let name = crate::util::dom_string(a.get(0))?;
        let Ok(page) = crate::target::page_of(s) else { return Ok(s.boolean(false)) };
        Ok(s.boolean(policy_creation_blocked(s, &page, &name, a.get(1).to_bool())?))
    })?;
    natives.set_atom("policyCreationBlocked", creation.value())?;
    let create_options = s.function("createParserOptions", |s, _this, a| {
        let invalid_receiver = || JsError::Type("Expected a TrustedTypePolicy receiver".into());
        let policy = a.get(0).as_object().ok_or_else(invalid_receiver)?;
        let callback = s.get_hidden(policy, POLICY_CALLBACK)?.and_then(|v| v.as_object()).ok_or_else(invalid_receiver)?;
        // The policy callback's input: the options as a `TrustedHTMLParserOptions` dictionary,
        // `runScripts` and, when given, `sanitizer` as a new Sanitizer (the caller's stays untouched).
        let (given, sanitizer) = ParserOptions::convert_full(s, a.get(1), ParseMode::Unsafe)?;
        let input = s.object();
        input.set_atom("runScripts", s.boolean(given.run_scripts))?;
        if let Some(config) = sanitizer {
            let page = crate::target::page_of(s)?;
            input.set_atom("sanitizer", crate::sanitizer::instance(s, &page, config)?)?;
        }
        let result = callback.call(None, &[input.value(), a.get(2)])?;
        let options = ParserOptions::convert(s, result)?;
        let proto = s.get_hidden(policy, OPTIONS_PROTOTYPE)?.ok_or_else(invalid_receiver)?;
        if let Some(realm) = s.object_realm(policy).filter(|r| r.id() != s.realm_id() && !r.is_disposed()) {
            return Ok(s.rehome(wrap_parser_options(&realm.scope()?, proto, options)?));
        }
        // A removed frame can retain its policy in another window. The
        // callback and public prototype still belong to its original realm.
        wrap_parser_options(s, proto, options)
    })?;
    natives.set_atom("createParserOptions", create_options.value())?;
    // A violation's report delivery (csp_report), after its event: the violated policy's
    // `report-uri` (not a `<meta>` policy's) or `report-to`. Args: policy text, report-only,
    // from a `<meta>`, directive, blocked, sample.
    let deliver = s.function("deliverReport", |s, _this, a| {
        if let Ok(page) = crate::target::page_of(s) {
            let text = |i: usize| crate::util::dom_string(a.get(i));
            let violation = crate::csp_report::Violation {
                policy: text(0)?,
                report_only: a.get(1).to_bool(),
                effective_directive: text(3)?,
                blocked: text(4)?,
                sample: text(5)?,
                // The document's own URL and referrer (left empty: `report_violation` takes them from the page), not
                // what script reads from a document it can edit.
                ..Default::default()
            };
            let targets = crate::csp_report::ReportTargets::from_policy(&violation.policy, a.get(2).to_bool());
            crate::csp_report::report_violation(&page, &violation, &targets);
        }
        Ok(s.undefined())
    })?;
    natives.set_atom("deliverReport", deliver.value())?;
    // documentURI(fallback) -> the `documentURI` of a violation event: the page's own URL stripped for reports (CSP3
    // "strip URL for use in reports": no fragment, no credentials), natively, never read back from script; in a worker,
    // whose URL the module can only read from its global, `fallback` through the same strip.
    let document_uri = s.function("documentURI", |s, _this, a| {
        let url = match crate::target::page_of(s) {
            Ok(page) if !crate::worker_scope::is_worker(s) => page.document_url(),
            _ => crate::util::dom_string(a.get(0))?,
        };
        Ok(s.string(&crate::csp_report::strip_url_for_report(&url)))
    })?;
    natives.set_atom("documentURI", document_uri.value())?;
    let normalize_html = s.function("normalizeHtml", |s, _this, a| {
        let input = crate::util::dom_string(a.get(0))?;
        let mut dom = pyro_dom::Dom::new();
        let doc = dom.create_document(pyro_dom::DocumentKind::Html, "about:blank");
        let div = dom.create_element(doc, "div").map_err(crate::util::dom_err)?;
        let frag = pyro_dom::parse::parse_setter_fragment(&mut dom, div, &input)
            .map_err(crate::util::dom_err)?;
        dom.append_child(div, frag).map_err(crate::util::dom_err)?;
        Ok(s.string(&dom.inner_html(div).map_err(crate::util::dom_err)?))
    })?;
    natives.set_atom("normalizeHtml", normalize_html.value())?;
    // eval and Function through hooks made here (patched JSC 0035), and the document's enforcement for them: the
    // verdict is computed natively ([`can_compile`]), the engine calls these functions, no script is involved.
    let install = s.function("installCompileHooks", |s, _this, a| {
        // The realm's own EvalError, taken from the intrinsics captured before page script ran (install.js).
        let eval_error = a.get(0).as_object().map(|ctor| pyro_js::Persistent::new(s, ctor.value()));
        let code_for_eval = s.function("codeForEval", move |s, _this, a| {
            Ok(match trusted_text(s, Kind::Script, a.get(0))? {
                Some(text) => {
                    // The engine does not ask `canCompile` for an eval of a TrustedScript (it is trusted), but CSP3
                    // HostEnsureCanCompileStrings still applies to it: `script-src` without 'unsafe-eval' refuses it
                    // (reported, located at the caller), unless Trusted Types are enforced and the policy has
                    // 'trusted-types-eval'. A refusal throws: returning null would make `eval(obj)` return `obj`.
                    if let Ok(page) = crate::target::page_of(s) {
                        let location =
                            if crate::csp::has_policies(&page) { crate::csp::SourceLocation::running(s) } else { None };
                        if !crate::csp::eval_allowed_at_tt(&page, &text, location.as_ref(), tt_level(&page) == 2) {
                            return Err(eval_refused(s, eval_error.as_ref()));
                        }
                    }
                    crate::csp::note_eval_source_url(s, &text);
                    s.string(&text)
                }
                None => s.null(),
            })
        })?;
        let can_compile_fn = s.function("canCompile", |s, _this, a| {
            let kind = crate::util::dom_string(a.get(0))?;
            let code = crate::util::dom_string(a.get(1))?;
            let rest: Vec<Value<'_>> = a.iter().skip(2).collect();
            let Ok(page) = crate::target::page_of(s) else { return Ok(s.boolean(true)) };
            let allowed = can_compile(s, &page, &kind, &code, &rest)?;
            if allowed && (kind == "eval" || kind == "function") {
                crate::csp::note_eval_source_url(s, &code);
            }
            Ok(s.boolean(allowed))
        })?;
        s.set_compile_strings_hooks(code_for_eval, can_compile_fn);
        if let Ok(page) = crate::target::page_of(s) {
            let level = eval_level(&page);
            page.tt_eval_level.set(level);
            s.set_trusted_types_enforcement(level as i32);
        }
        Ok(s.undefined())
    })?;
    natives.set_atom("installCompileHooks", install.value())?;
    // isEventHandler(name) -> whether `name` (lowercase, `onclick`) is an event handler content
    // attribute of some element: GlobalEventHandlers, WindowEventHandlers (`<body>`), the
    // Fullscreen and SVG animation handlers and the elements' own, for `getAttributeType`.
    let is_handler = s.function("isEventHandler", |s, _this, a| {
        let name = crate::util::dom_string(a.get(0))?;
        Ok(s.boolean(is_event_handler_name(&name)))
    })?;
    natives.set_atom("isEventHandler", is_handler.value())?;
    // sourceLocation() -> [sourceFile, lineNumber, columnNumber] of the page script on the
    // stack (the file stripped for reports), or null when there is none: a Trusted Types
    // violation's location, read when it happens.
    let location = s.function("sourceLocation", |s, _this, _a| match crate::csp::SourceLocation::running(s) {
        Some(at) => Ok(s
            .array(&[s.string(&at.source_file), s.number(f64::from(at.line)), s.number(f64::from(at.column))])?
            .value()),
        None => Ok(s.null()),
    })?;
    natives.set_atom("sourceLocation", location.value())?;
    Ok(natives)
}

/// The `EvalError` an eval refused by CSP throws: made by the realm's pristine constructor (`eval_error`), a
/// TypeError if the module was not given one.
fn eval_refused(s: &Scope<'_>, eval_error: Option<&pyro_js::Persistent>) -> JsError {
    const MESSAGE: &str = "Refused to evaluate a string as JavaScript because 'unsafe-eval' is not an allowed source of script in the Content Security Policy of this document.";
    match eval_error.and_then(|ctor| ctor.get(s).as_object()).and_then(|ctor| ctor.construct(&[s.string(MESSAGE)]).ok()) {
        Some(error) => JsError::thrown(pyro_js::Persistent::new(s, error.value())),
        None => JsError::Type(MESSAGE.into()),
    }
}

/// The eval/Function enforcement the document's policies ask for: Trusted Types' level
/// ([`tt_level`]) or CSP's (`'unsafe-eval'` missing, `crate::csp::eval_level`), the higher.
pub(crate) fn eval_level(page: &PageDom) -> u8 {
    tt_level(page).max(crate::csp::eval_level(page))
}

/// Trusted Types' part of [`eval_level`]: 2 when an enforced policy has
/// `require-trusted-types-for 'script'`, 1 when only report-only ones do, else 0.
pub(crate) fn tt_level(page: &PageDom) -> u8 {
    let dom = page.dom.borrow();
    let mut level = 0;
    for policy in dom.trusted_types_policies(page.document()) {
        if requires_script(&policy.text) {
            level = level.max(if policy.report_only { 1 } else { 2 });
        }
    }
    level
}

/// Before a classic script of the page runs in its main realm `s`: eval and Function follow the
/// document's `require-trusted-types-for` (a `<meta>` CSP can add it while the document parses).
/// Makes the Trusted Types module (which installs the hooks) when a policy first asks.
pub fn sync_compile_strings(s: &Scope<'_>, page: &Rc<PageDom>) {
    if page.dom.borrow().csp_policies(page.document()).is_empty() && page.tt_eval_level.get() == 0 {
        return;
    }
    // WebAssembly compilation follows the same policies (`'wasm-unsafe-eval'`).
    crate::csp::sync_wasm_gate(s, page);
    let level = eval_level(page);
    if level == page.tt_eval_level.get() {
        return;
    }
    if MODULE.existing(s, page).ok().flatten().is_none() {
        // Loading it installs the hooks with the current level.
        let _ = MODULE.module(s, page);
        return;
    }
    page.tt_eval_level.set(level);
    s.set_trusted_types_enforcement(level as i32);
}

/// A CSP `<meta>` joined `page`'s document (a post-connection step, before the inserting DOM call
/// returns): eval and Function follow its policies from now on, in a realm no classic script of
/// the document runs in next (`win.eval(...)` from another window; [`sync_compile_strings`]).
pub fn policy_added(page: &Rc<PageDom>) {
    let Some(realm) = page.main_world_realm() else { return };
    let Ok(scope) = realm.scope() else { return };
    sync_compile_strings(&scope, page);
}

/// HTML "timer initialization steps" for the string handler `handler` of `setTimeout` /
/// `setInterval` (`sink`: "Window setTimeout", "WorkerGlobalScope setInterval", ...), checked
/// when the timer is set, as Chrome: Trusted Types first (a TrustedScript, else what the default
/// policy makes of the string; a TypeError when an enforced policy rejects it), then CSP's
/// string compilation check (`crate::csp::eval_allowed`, its violation reported now even when
/// the timer is cleared right away). `None`: blocked, the timer is not set (it returns 0).
pub fn timer_handler_source(s: &Scope<'_>, page: &Rc<PageDom>, handler: Value<'_>, sink: &str) -> JsResult<Option<String>> {
    let code = compliant_string(s, page, Kind::Script, handler, sink, false)?;
    // Its violation is located at the script that set the timer.
    let location = if crate::csp::has_policies(page) { crate::csp::SourceLocation::running(s) } else { None };
    Ok(crate::csp::eval_allowed_at_tt(page, &code, location.as_ref(), tt_level(page) == 2).then_some(code))
}

/// Whether the document's policies have `require-trusted-types-for 'script'`: the script sinks
/// (HTML parsing, script text and URLs, `javascript:` navigation) then take Trusted Types values,
/// or what the default policy makes of a string.
pub(crate) fn requires_for_script(page: &PageDom) -> bool {
    requires_for_script_in(page, page.document())
}

/// [`requires_for_script`] for the document `doc` (an element's node document, which an
/// adopted element changed).
pub(crate) fn requires_for_script_in(page: &PageDom, doc: pyro_dom::NodeId) -> bool {
    let dom = page.dom.borrow();
    dom.trusted_types_policies(doc).iter().any(|policy| requires_script(&policy.text))
}

/// The directives of one serialized policy, as the engine's CSP parser reads them (the first of a name wins).
fn directives_of(text: &str) -> Vec<pyro_net::csp::Directive> {
    use pyro_net::csp::{Disposition, Policy, PolicySource};
    Policy::parse(text, PolicySource::Header, Disposition::Enforce).directives
}

/// Whether the policy `text` has `require-trusted-types-for 'script'` (the first directive of the name decides, as
/// CSP parses a policy). No allocation: sinks ask this on every use.
fn requires_script(text: &str) -> bool {
    // CSP3 2.2.1: a directive with a code point outside the grammar is ignored whole, so the next one of the name counts.
    for directive in text.split(';').filter(|d| pyro_net::csp::is_valid_directive_text(d)) {
        let mut tokens = directive.split(|c| matches!(c, '\t' | '\n' | '\x0c' | '\r' | ' ')).filter(|t| !t.is_empty());
        let Some(name) = tokens.next() else { continue };
        if name.eq_ignore_ascii_case("require-trusted-types-for") {
            return tokens.any(|v| v == "'script'");
        }
    }
    false
}

/// Whether `javascript:` + `script` parses as a URL (a string an authority-looking `//host:port`
/// makes unparsable: `//make:invalid/` has an invalid port; any other string is an opaque path).
fn parses_as_javascript_url(script: &str) -> bool {
    url::Url::parse(&format!("javascript:{script}")).is_ok()
}

/// The script a `javascript:` URL runs (`source`: its percent-decoded script), through the
/// document's Trusted Types: as it is unless the document requires them, else what its default
/// policy makes of it at the "Location href" sink; `None` (the navigation is not run) when that
/// fails or the policy throws.
pub fn javascript_url_script(s: &Scope<'_>, page: &Rc<PageDom>, source: &str) -> Option<String> {
    if !requires_for_script(page) {
        return Some(source.to_owned());
    }
    match compliant_string(s, page, Kind::Script, s.string(source), "Location href", false) {
        Ok(script) => {
            // Trusted Types "Should navigation request of type be blocked by Trusted Types?" step 7: what the
            // default policy made must still be a javascript: URL ("javascript:" + the string parses);
            // else the original script is the sample of a sink violation, and an enforced policy
            // blocks the navigation without an exception.
            if script != source && !parses_as_javascript_url(&script) {
                match sink_violation(s, page, "Location href", source) {
                    Ok(true) => return None,
                    Ok(false) => return Some(source.to_owned()),
                    Err(e) => {
                        s.report_exception(&e);
                        return None;
                    }
                }
            }
            Some(script)
        }
        Err(e) => {
            if matches!(e, JsError::Type(_)) {
                None
            } else {
                // Trusted Types pre-navigation check: a throwing default policy produces a violation
                // without rethrowing; an enforced policy blocks, a report-only one runs the script.
                match sink_violation(s, page, "Location href", source) {
                    Ok(true) => None,
                    Ok(false) => Some(source.to_owned()),
                    Err(err) => {
                        s.report_exception(&err);
                        None
                    }
                }
            }
        }
    }
}

/// Trusted Types "prepare the script text" (slot value verification) for the script element
/// `el` whose child text content is `text`, as "prepare the script element" runs it: the text as
/// it is while it is the script's [[ScriptText]] (`Dom::script_text`: what its parser or a
/// trusted sink gave it) or the document does not require Trusted Types; else what the default
/// policy makes of it at the "HTMLScriptElement text" or "SVGScriptElement text" sink. `None`
/// (the script is not prepared) when that fails or the policy throws.
pub fn script_source(s: &Scope<'_>, page: &Rc<PageDom>, el: pyro_dom::NodeId, text: &str) -> Option<String> {
    let (doc, svg) = {
        let dom = page.dom.borrow();
        let doc = dom.node_document(el).unwrap_or_else(|_| page.document());
        if !requires_for_script_in(page, doc) || dom.script_text(el) == text {
            return Some(text.to_owned());
        }
        (doc, dom.element(el).is_ok_and(|e| !e.is_html()))
    };
    let sink = if svg { "SVGScriptElement text" } else { "HTMLScriptElement text" };
    match compliant_string_in(s, page, doc, Kind::Script, s.string(text), sink, false) {
        Ok(script) => Some(script),
        Err(e) => {
            if !matches!(e, JsError::Type(_)) {
                s.report_exception(&e);
            }
            None
        }
    }
}

/// Whether the script element `el` needs [`script_source`] before it is prepared with `text`:
/// its document requires Trusted Types and `text` is not its [[ScriptText]]. No JavaScript runs.
pub fn script_source_unverified(page: &PageDom, el: pyro_dom::NodeId, text: &str) -> bool {
    let dom = page.dom.borrow();
    let doc = dom.node_document(el).unwrap_or_else(|_| page.document());
    drop(dom);
    requires_for_script_in(page, doc) && page.dom.borrow().script_text(el) != text
}

/// Whether `local` (case-sensitive: `onclick`) names an event handler content attribute of some
/// element: GlobalEventHandlers, WindowEventHandlers (not only on `<body>`), the Fullscreen,
/// SVG animation, permission element, canvas and media element (EME) handlers. Trusted Types decides by the name alone
/// (`getAttributeType` and `setAttribute` agree), not by the element it is set on.
pub(crate) fn is_event_handler_name(local: &str) -> bool {
    let Some(ty) = local.strip_prefix("on") else { return false };
    crate::handlers::GLOBAL.contains(&ty)
        || crate::handlers::WINDOW.contains(&ty)
        || crate::handlers::FULLSCREEN.contains(&ty)
        || crate::handlers::PERMISSION_ELEMENT.contains(&ty)
        || crate::handlers::CANVAS_ELEMENT.contains(&ty)
        || crate::handlers::MEDIA_ELEMENT.contains(&ty)
        || crate::handlers::SVG_ANIMATION_ATTRIBUTES.iter().any(|(name, _)| *name == ty)
}

/// Trusted Types "get Trusted Types-compliant attribute value": the kind an attribute of `el`
/// takes and its sink name (an event handler content attribute of the element: TrustedScript,
/// "Element onclick"; `iframe srcdoc`: TrustedHTML; HTML `script src` and SVG `script href`:
/// TrustedScriptURL), `None` for any other. `local` is compared as given (setAttribute lowercases
/// it first for an HTML element; setAttributeNS does not).
pub(crate) fn attribute_kind(page: &PageDom, el: pyro_dom::NodeId, local: &str, ns: Option<&str>) -> Option<(Kind, String)> {
    let dom = page.dom.borrow();
    let e = dom.element(el).ok()?;
    let tag = &*e.name.local;
    let html = e.is_html();
    let svg = e.namespace() == &markup5ever::ns!(svg);
    let mathml = e.namespace() == &markup5ever::ns!(mathml);
    match ns.filter(|ns| !ns.is_empty()) {
        // An event handler content attribute of any HTML, SVG or MathML element: the name alone
        // decides, whatever the element (Chrome, and `getAttributeType("dummy", "onunload")`).
        None if (html || svg || mathml) && is_event_handler_name(local) => {
            Some((Kind::Script, format!("Element {local}")))
        }
        None if html && tag == "iframe" && local == "srcdoc" => Some((Kind::Html, "HTMLIFrameElement srcdoc".into())),
        None if html && tag == "script" && local == "src" => Some((Kind::ScriptUrl, "HTMLScriptElement src".into())),
        None if svg && tag == "script" && local == "href" => Some((Kind::ScriptUrl, "SVGScriptElement href".into())),
        Some("http://www.w3.org/1999/xlink") if svg && tag == "script" && local == "href" => {
            Some((Kind::ScriptUrl, "SVGScriptElement href".into()))
        }
        _ => None,
    }
}

/// An attribute value set through `setAttribute`/`setAttributeNS`, made compliant when the
/// attribute is a Trusted Types sink and the document requires Trusted Types.
pub(crate) fn attribute_value(
    s: &Scope<'_>,
    page: &Rc<PageDom>,
    el: pyro_dom::NodeId,
    local: &str,
    ns: Option<&str>,
    value: Value<'_>,
) -> JsResult<Option<String>> {
    // The element's node document's policies (an adopted element follows its new document).
    let Ok(doc) = page.dom.borrow().node_document(el) else { return Ok(None) };
    if !requires_for_script_in(page, doc) {
        return Ok(None);
    }
    match attribute_kind(page, el, local, ns) {
        Some((kind, sink)) => compliant_string_in(s, page, doc, kind, value, &sink, false).map(Some),
        None => Ok(None),
    }
}

/// Converted (TrustedHTML or DOMString) argument, before a positional HTML
/// method reads its following options dictionary or invokes the default policy.
pub(crate) enum HtmlInput {
    Trusted(String),
    String(String),
}

impl HtmlInput {
    pub(crate) fn convert(s: &Scope<'_>, value: Value<'_>) -> JsResult<Self> {
        if let Some(object) = value.as_object() {
            if let Some(data) = s.get_hidden(object, HTML_DATA)? {
                return Ok(Self::Trusted(crate::util::dom_string(data)?));
            }
        }
        Ok(Self::String(crate::util::dom_string(value)?))
    }

    /// Resolve parser options before applying the HTML policy. A branded
    /// options object or a successful options policy approves this parse.
    pub(crate) fn for_html_insertion(
        self,
        s: &Scope<'_>,
        page: &Rc<PageDom>,
        options: Value<'_>,
        sink: &str,
    ) -> JsResult<(String, ParserOptions)> {
        self.for_html_insertion_as(s, page, options, sink, ParseMode::Unsafe)
    }

    /// [`Self::for_html_insertion`] for the method `mode` names: a safe method's (`setHTML`,
    /// `appendHTML`, ...) options carry no `runScripts` and always filter (the default sanitizer,
    /// the built-in safe baseline).
    pub(crate) fn for_html_insertion_as(
        self,
        s: &Scope<'_>,
        page: &Rc<PageDom>,
        options: Value<'_>,
        sink: &str,
        mode: ParseMode,
    ) -> JsResult<(String, ParserOptions)> {
        // The safe methods are not Trusted Types sinks: the sanitizer makes their markup safe, so
        // neither the default policy's `createHTML` nor its `createParserOptions` is consulted.
        if mode == ParseMode::Safe {
            let options = ParserOptions::convert_with(s, options, mode)?;
            return Ok((match self { Self::Trusted(html) | Self::String(html) => html }, options));
        }
        let (options, vetted) = parser_options_with(s, page, options, sink, false, mode)?;
        if vetted {
            return Ok((match self { Self::Trusted(html) | Self::String(html) => html }, options));
        }
        Ok((self.compliant(s, page, sink)?, options))
    }

    pub(crate) fn compliant(self, s: &Scope<'_>, page: &Rc<PageDom>, sink: &str) -> JsResult<String> {
        match self {
            Self::Trusted(html) => Ok(html),
            Self::String(html) if requires_for_script(page) => {
                compliant_string(s, page, Kind::Html, s.string(&html), sink, false)
            }
            Self::String(html) => Ok(html),
        }
    }
}

/// Convert and vet the complete options snapshot before parsing. A streaming
/// sink has no separate HTML argument on which to enforce a missing policy.
pub(crate) fn parser_options(
    s: &Scope<'_>, page: &Rc<PageDom>, value: Value<'_>, sink: &str, streaming: bool,
) -> JsResult<(ParserOptions, bool)> {
    parser_options_with(s, page, value, sink, streaming, ParseMode::Unsafe)
}

/// [`parser_options`] for the method `mode` names: a safe method does not read `runScripts` and
/// the built-in safe baseline applies to every sanitizer.
pub(crate) fn parser_options_with(
    s: &Scope<'_>, page: &Rc<PageDom>, value: Value<'_>, sink: &str, streaming: bool, mode: ParseMode,
) -> JsResult<(ParserOptions, bool)> {
    parser_options_inner(s, page, value, sink, streaming, mode, None)
}

/// The markup and parser options of a legacy HTML sink (`innerHTML`, `outerHTML`,
/// `insertAdjacentHTML`, `createContextualFragment`), which take no options argument: a document
/// that requires Trusted Types asks the default policy's `createParserOptions` for them, with the
/// sink's name and `{runScripts: initial_run_scripts}` as input (false for the setters, true for
/// `createContextualFragment`, whose scripts run once inserted); what it returns (a sanitizer, or
/// `runScripts`) applies even to a `TrustedHTML` value. A policy that does not return options (none
/// at all, or no `createParserOptions`) leaves the sink as it was; one that returns nothing is a
/// violation, reported before the markup's own. `null_is_empty`: a `null` value is the empty string.
pub(crate) fn legacy_html(
    s: &Scope<'_>,
    page: &Rc<PageDom>,
    value: Value<'_>,
    sink: &str,
    null_is_empty: bool,
    initial_run_scripts: bool,
    is_xml: bool,
) -> JsResult<(String, ParserOptions)> {
    let defaults = ParserOptions { run_scripts: initial_run_scripts, ..ParserOptions::default() };
    if !requires_for_script(page) {
        let html = if null_is_empty { crate::util::null_to_empty(value) } else { crate::util::dom_string(value) }?;
        return Ok((html, defaults));
    }
    let input = if null_is_empty && value.is_null() { HtmlInput::String(String::new()) } else { HtmlInput::convert(s, value)? };
    if is_xml {
        return Ok((input.compliant(s, page, sink)?, defaults));
    }
    let (options, vetted) = parser_options_inner(s, page, s.undefined(), sink, false, ParseMode::Unsafe, Some(initial_run_scripts))?;
    if vetted {
        return Ok((match input { HtmlInput::Trusted(html) | HtmlInput::String(html) => html }, options));
    }
    Ok((input.compliant(s, page, sink)?, options))
}

/// [`parser_options_with`]; `initial_run_scripts` is the `runScripts` the default policy's callback
/// is given and a policy-less parse uses when `value` has none to say (a legacy sink's).
fn parser_options_inner(
    s: &Scope<'_>,
    page: &Rc<PageDom>,
    value: Value<'_>,
    sink: &str,
    streaming: bool,
    mode: ParseMode,
    initial_run_scripts: Option<bool>,
) -> JsResult<(ParserOptions, bool)> {
    if mode == ParseMode::Safe {
        // Not a Trusted Types sink (see `for_html_insertion_as`): a plain `SetHTMLOptions` conversion.
        return Ok((ParserOptions::convert_with(s, value, mode)?, false));
    }
    if let Some(wrapper) = s.unwrap::<TrustedValue>(value) {
        if let Some(snapshot) = wrapper.as_ref() {
            return Ok((snapshot.clone(), true));
        }
    }
    let (mut options, sanitizer) = ParserOptions::convert_full(s, value, mode)?;
    if let Some(run_scripts) = initial_run_scripts {
        options.run_scripts = run_scripts;
    }
    if requires_for_script(page) {
        let module = MODULE.module(s, page)?;
        let callback = module.get("defaultParserOptions")?.as_object()
            .ok_or_else(|| JsError::Type("Trusted Types are unavailable".into()))?;
        // The callback's input holds the sanitizer as a new Sanitizer (a copy it may change).
        let sanitizer = match sanitizer {
            Some(config) => crate::sanitizer::instance(s, page, config)?,
            None => s.undefined(),
        };
        let result = callback.call(None, &[s.boolean(options.run_scripts), s.string(sink), sanitizer])?;
        if !result.is_null() && !result.is_undefined() {
            return Ok((ParserOptions::convert_with(s, result, mode)?, true));
        }
        if (streaming || options.needs_vetting || result.is_null()) && sink_violation(s, page, sink, "")? {
            return Err(JsError::Type("This document requires trusted HTML parser options".into()));
        }
    }
    Ok((options, false))
}

/// The Trusted Types a sink takes.
#[derive(Clone, Copy)]
pub(crate) enum Kind {
    Html,
    Script,
    ScriptUrl,
}

/// Trusted Types "get Trusted Type compliant string" for `value` at `sink` (`"Element innerHTML"`):
/// the value as it is when the document does not require Trusted Types; else the data of a
/// Trusted* value of the kind, else what the default policy makes of the string; a TypeError
/// when there is no default policy or it gives nothing.
/// `null_is_empty`: the sink's IDL type treats `null` as the empty string (`[LegacyNullToEmptyString]`).
pub(crate) fn compliant_string(
    s: &Scope<'_>,
    page: &Rc<PageDom>,
    kind: Kind,
    value: Value<'_>,
    sink: &str,
    null_is_empty: bool,
) -> JsResult<String> {
    compliant_string_in(s, page, page.document(), kind, value, sink, null_is_empty)
}

/// [`compliant_string`] under the policies of the document `doc`.
pub(crate) fn compliant_string_in(
    s: &Scope<'_>,
    page: &Rc<PageDom>,
    doc: pyro_dom::NodeId,
    kind: Kind,
    value: Value<'_>,
    sink: &str,
    null_is_empty: bool,
) -> JsResult<String> {
    let plain = |value: Value<'_>| if null_is_empty { crate::util::null_to_empty(value) } else { crate::util::dom_string(value) };
    if !requires_for_script_in(page, doc) {
        return plain(value);
    }
    // A Trusted* value of the kind is read natively from its host object's hidden slot.
    if let Some(text) = trusted_text(s, kind, value)? {
        return Ok(text);
    }
    let (method, name) = match kind {
        Kind::Html => ("createHTML", "TrustedHTML"),
        Kind::Script => ("createScript", "TrustedScript"),
        Kind::ScriptUrl => ("createScriptURL", "TrustedScriptURL"),
    };
    let input = plain(value)?;
    // The default policy's callback is page code by design; whether its answer is one is decided here.
    let result = call_default_policy(s, page, method, &input, name, sink)?;
    if result.is_null() || result.is_undefined() {
        // A violation, reported to every policy that requires Trusted Types; blocked when one
        // of them is enforced (report-only ones let the string through).
        let enforced = sink_violation_in(s, page, doc, sink, &input)?;
        if enforced {
            return Err(JsError::Type(format!("Failed to set '{sink}': This document requires '{name}' assignment.").into()));
        }
        return Ok(input);
    }
    crate::util::dom_string(result)
}

fn unavailable() -> JsError {
    JsError::Type("Trusted Types are unavailable".into())
}

/// The text of the Trusted* value `value` of `kind`: what its host object's hidden slot holds, `None` for
/// anything that is not one (a string, an object the page made, a value of another kind).
pub(crate) fn trusted_text(s: &Scope<'_>, kind: Kind, value: Value<'_>) -> JsResult<Option<String>> {
    let Some(object) = value.as_object() else { return Ok(None) };
    let key = match kind {
        Kind::Html => HTML_DATA,
        Kind::Script => SCRIPT_DATA,
        Kind::ScriptUrl => SCRIPT_URL_DATA,
    };
    match s.get_hidden(object, key)? {
        Some(text) if text.as_string().is_some() => Ok(Some(crate::util::dom_string(text)?)),
        _ => Ok(None),
    }
}

/// The default policy's value for a sink ("get Trusted Type compliant string"): undefined without a default
/// policy, null when it has no such callback, else what the callback returned.
fn call_default_policy<'s>(
    s: &Scope<'s>,
    page: &Rc<PageDom>,
    method: &str,
    input: &str,
    name: &str,
    sink: &str,
) -> JsResult<Value<'s>> {
    let module = MODULE.module(s, page)?;
    let call = module.get("callDefaultPolicy")?.as_object().ok_or_else(unavailable)?;
    call.call(None, &[s.string(method), s.string(input), s.string(name), s.string(sink)])
}

/// The policies of the realm's document that have Trusted Types directives (cloned: script may run while they are used).
fn policies_of(page: &PageDom) -> Vec<pyro_dom::CspPolicy> {
    page.dom.borrow().trusted_types_policies(page.document()).to_vec()
}

/// The first 40 UTF-16 code units of `text`, as a violation's sample is clipped
/// (keeping a trailing surrogate pair intact, length 41 if the 40th unit is a high surrogate).
fn clipped(text: &str) -> String {
    let mut utf16_len = 0usize;
    let mut end = text.len();
    for (idx, ch) in text.char_indices() {
        utf16_len += ch.len_utf16();
        if utf16_len >= 40 {
            end = idx + ch.len_utf8();
            break;
        }
    }
    text[..end].to_owned()
}

/// Fires and delivers one violation of `policy` (trusted_types.js `report`: the event and the report in a task).
fn report(
    s: &Scope<'_>,
    page: &Rc<PageDom>,
    policy: &pyro_dom::CspPolicy,
    directive: &str,
    blocked: &str,
    sample: &str,
) -> JsResult<()> {
    let module = MODULE.module(s, page)?;
    let report = module.get("reportViolation")?.as_object().ok_or_else(unavailable)?;
    // The verdict never depends on the report: an exception from it (a listener, a patched getter) is the page's own
    // to see as an error report, not a way to turn a block into an allow.
    if let Err(e) = report.call(
        None,
        &[
            s.string(&policy.text),
            s.boolean(policy.report_only),
            s.boolean(policy.meta),
            s.string(directive),
            s.string(blocked),
            s.string(sample),
        ],
    ) {
        if matches!(e, JsError::Terminated | JsError::ContextDestroyed) {
            return Err(e);
        }
        s.report_exception(&e);
    }
    Ok(())
}

/// Trusted Types `tt-policy-name` ABNF:
/// `1*( ALPHA / DIGIT / "-" / "#" / "=" / "_" / "/" / "@" / "." / "%" )`.
fn is_valid_tt_policy_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'#' | b'=' | b'_' | b'/' | b'@' | b'.' | b'%'))
}

/// CSP "Should Trusted Type policy creation be blocked by Content Security Policy?": each policy's `trusted-types`
/// directive must list `name` (or `*`) and, for a name already created, `'allow-duplicates'`. A violation is
/// reported to every policy it violates; whether an enforced one blocks.
fn policy_creation_blocked(s: &Scope<'_>, page: &Rc<PageDom>, name: &str, duplicate: bool) -> JsResult<bool> {
    let mut blocked = false;
    for policy in policies_of(page) {
        let directives = directives_of(&policy.text);
        let Some(directive) = directives.iter().find(|d| d.name == "trusted-types") else { continue };
        let allows_duplicates = directive.value.iter().any(|v| v.eq_ignore_ascii_case("'allow-duplicates'"));
        let names_it = directive.value.iter().any(|v| v == "*" || (is_valid_tt_policy_name(v) && v == name));
        if (duplicate && !allows_duplicates) || !names_it {
            report(s, page, &policy, "trusted-types", "trusted-types-policy", &clipped(name))?;
            if !policy.report_only {
                blocked = true;
            }
        }
    }
    Ok(blocked)
}

/// HostEnsureCanCompileStrings, as the engine's hooks call it for `kind` "Function" (with the constructor's
/// arguments `rest`), "eval" or "indirect-eval": Trusted Types first (when its policies ask for it), then CSP's
/// `'unsafe-eval'` (which reports its violation).
fn can_compile(s: &Scope<'_>, page: &Rc<PageDom>, kind: &str, code: &str, rest: &[Value<'_>]) -> JsResult<bool> {
    if tt_level(page) > 0 && !trusted_types_can_compile(s, page, kind, code, rest)? {
        return Ok(false);
    }
    // A violation is reported otherwise, located at the script that called eval or Function. Asked after Trusted
    // Types passed `code`: with them enforced, CSP3 `'trusted-types-eval'` lets a policy allow compilation.
    let mut location = if crate::csp::has_policies(page) { crate::csp::SourceLocation::running(s) } else { None };
    // JSC's stack frame for direct `eval(...)` points at `(`, 4 columns past the start of `eval`.
    if kind == "eval" {
        if let Some(loc) = location.as_mut() {
            if loc.column > 4 {
                loc.column -= 4;
            }
        }
    }
    Ok(crate::csp::eval_allowed_at_tt(page, code, location.as_ref(), tt_level(page) == 2))
}

/// Trusted Types' HostEnsureCanCompileStrings: a Function made of TrustedScripts only passes; else the default
/// policy's createScript must give the code back unchanged, or the violation is reported (and blocks under an
/// enforced policy).
fn trusted_types_can_compile(
    s: &Scope<'_>,
    page: &Rc<PageDom>,
    kind: &str,
    code: &str,
    rest: &[Value<'_>],
) -> JsResult<bool> {
    let sink = if kind == "Function" { "Function" } else { "eval" };
    if kind == "Function" && !rest.is_empty() {
        let mut all_trusted = true;
        for argument in rest {
            if trusted_text(s, Kind::Script, *argument)?.is_none() {
                all_trusted = false;
                break;
            }
        }
        if all_trusted {
            return Ok(true);
        }
    }
    let value = call_default_policy(s, page, "createScript", code, "TrustedScript", sink)?;
    if value.is_null() || value.is_undefined() {
        // A Function violation's sample is its source without the synthesized `function anonymous` header
        // (Chrome: `(a,b\n) {\nbody\n}`); the default policy and the comparison below see all of `code`.
        let sample = if kind == "Function" {
            ["async function* anonymous", "async function anonymous", "function* anonymous", "function anonymous"]
                .iter()
                .find_map(|header| code.strip_prefix(header))
                .unwrap_or(code)
        } else {
            code
        };
        return Ok(!sink_violation(s, page, sink, sample)?);
    }
    Ok(crate::util::dom_string(value)? == code)
}

/// Report an unvetted value to applicable CSP policies and return whether any blocks it ("Should sink type
/// mismatch violation be blocked by Content Security Policy?"): every policy with `require-trusted-types-for
/// 'script'` gets the violation; an enforced one blocks.
pub(crate) fn sink_violation(s: &Scope<'_>, page: &Rc<PageDom>, sink: &str, input: &str) -> JsResult<bool> {
    sink_violation_in(s, page, page.document(), sink, input)
}

pub(crate) fn sink_violation_in(
    s: &Scope<'_>,
    page: &Rc<PageDom>,
    doc: pyro_dom::NodeId,
    sink: &str,
    input: &str,
) -> JsResult<bool> {
    let mut enforced = false;
    let policies = page.dom.borrow().trusted_types_policies(doc).to_vec();
    for policy in policies {
        if !requires_script(&policy.text) {
            continue;
        }
        let sample = format!("{sink}|{}", clipped(input));
        report(s, page, &policy, "require-trusted-types-for", "trusted-types-sink", &sample)?;
        if !policy.report_only {
            enforced = true;
        }
    }
    Ok(enforced)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_require_trusted_types_for_directive_decides() {
        assert!(requires_script("require-trusted-types-for 'script'"));
        assert!(requires_script("script-src 'self'; require-trusted-types-for 'script'"));
        assert!(requires_script("Require-Trusted-Types-For\t'script'"));
        assert!(requires_script("require-trusted-types-for 'foo' 'script'"));
        // CSP keeps the first directive of a name: a later one is ignored.
        assert!(!requires_script("require-trusted-types-for 'foo'; require-trusted-types-for 'script'"));
        assert!(!requires_script("require-trusted-types-for"));
        // A directive with a code point outside the CSP grammar is ignored whole: the next of the name counts.
        assert!(!requires_script("require-trusted-types-for 'script'\u{a1}"));
        assert!(requires_script("require-trusted-types-for 'foo'\u{a1}; require-trusted-types-for 'script'"));
        assert!(!requires_script("trusted-types default; script-src 'self'"));
        assert!(!requires_script(""));
    }

    #[test]
    fn directives_are_read_as_the_engines_csp_parser_reads_them() {
        let ds = directives_of("Trusted-Types a  b\t*; trusted-types c; script-src 'none'");
        assert_eq!(ds.len(), 2);
        assert_eq!(ds[0].name, "trusted-types");
        assert_eq!(ds[0].value, ["a", "b", "*"]);
        assert_eq!(ds[1].name, "script-src");
    }

    #[test]
    fn samples_are_clipped_to_forty_utf16_units() {
        assert_eq!(clipped(&"a".repeat(50)).len(), 40);
        assert_eq!(clipped("short"), "short");
        // An astral character is two units: twenty of them fill forty.
        assert_eq!(clipped(&"\u{1F600}".repeat(30)).chars().count(), 20);
    }

    #[test]
    fn a_default_policy_result_with_an_invalid_authority_is_not_a_javascript_url() {
        // WPT trusted-types/navigate-to-javascript-url-004's default policy returns this.
        assert!(!parses_as_javascript_url("//make:invalid/"));
        assert!(parses_as_javascript_url("executeJavaScript();"));
        assert!(parses_as_javascript_url("//make/valid"));
    }

    #[test]
    fn policy_name_grammar_matches_trusted_types_abnf() {
        assert!(is_valid_tt_policy_name("policy-name=1_/@.%#"));
        assert!(!is_valid_tt_policy_name(""));
        assert!(!is_valid_tt_policy_name("policy*name"));
        assert!(!is_valid_tt_policy_name("policy$name"));
        assert!(!is_valid_tt_policy_name("policy?name"));
        assert!(!is_valid_tt_policy_name("policy!name"));
    }
}
