// Trusted Types (https://w3c.github.io/trusted-types/dist/spec/), made on a realm's first use
// (trusted_types.rs): TrustedHTML, TrustedScript, TrustedScriptURL, TrustedTypePolicy,
// TrustedTypePolicyFactory and the realm's `trustedTypes` factory. `native` reports what the
// realm's CSP allows for policy names (`trusted-types` directive); with no such directive every
// name is allowed, more than once.
((native, I) => {
  'use strict';
  // Everything the language gives this module comes from `I`, the realm's intrinsics captured before page script ran
  // (install.js): the module is made on the page's first use, after the page replaced what it liked. What Trusted Types
  // decides is decided natively (trusted_types.rs): a value's type is a hidden slot of the host object `native.makeValue`
  // made, a policy's name and callbacks are another, and the verdicts of the sinks, of eval and of policy creation are
  // computed from the document's CSP text in Rust. This script is the WebIDL surface and the policies' callbacks (page
  // code by design), the violation event and its report.
  const {
    apply, construct, TypeError: TypeError_, EvalError: EvalError_, String: String_, defineProperty, getOwnPropertyDescriptor, freeze, isFrozen, isArray, keys, append,
    strToLowerCase, symbolToStringTag, newWeakMap, weakMapGet, weakMapSet, global, setTimeout: pristineSetTimeout,
  } = I;
  const EventBase = I.Event ?? global.Event;
  // Fires `event` at `target` with EventTarget's own dispatchEvent (the live method when the realm had none at install).
  const fire = (target, event) => (I.dispatchEvent === undefined ? target.dispatchEvent(event) : apply(I.dispatchEvent, target, [event]));
  const illegal = () => new TypeError_('Illegal constructor');
  const ILLEGAL = freeze({ __proto__: null });

  // A Trusted* object: a host object whose hidden slot holds its text, made only by `native.makeValue`.
  function makeTrusted(Ctor, value) {
    const obj = native.makeValue(kindOf(Ctor), Ctor.prototype, value);
    defineProperty(obj, symbolToStringTag, { __proto__: null, value: Ctor.name, configurable: true });
    return obj;
  }
  const kindOf = (Ctor) => (Ctor === TrustedHTML ? 'html' : Ctor === TrustedScript ? 'script' : 'scriptURL');
  function dataOf(Ctor, self, what) {
    const text = native.trustedText(kindOf(Ctor), self);
    if (text === null) throw new TypeError_(`Failed to execute '${what}' on '${Ctor.name}': Illegal invocation`);
    return text;
  }
  function makeEnumerable(proto, names) {
    for (let i = 0; i < names.length; i++) {
      const k = names[i];
      const d = getOwnPropertyDescriptor(proto, k);
      if (d) {
        d.enumerable = true;
        defineProperty(proto, k, d);
      }
    }
  }
  function trustedClass(name) {
    const Ctor = {
      [name]: class {
        constructor() { throw illegal(); }
        toString() { return dataOf(Ctor, this, 'toString'); }
        toJSON() { return dataOf(Ctor, this, 'toJSON'); }
      },
    }[name];
    makeEnumerable(Ctor.prototype, ['toString', 'toJSON']);
    defineProperty(Ctor.prototype, symbolToStringTag, { __proto__: null, value: name, configurable: true });
    return Ctor;
  }
  const TrustedHTML = trustedClass('TrustedHTML');
  const TrustedScript = trustedClass('TrustedScript');
  const TrustedScriptURL = trustedClass('TrustedScriptURL');
  const literalClasses = [TrustedHTML, TrustedScript, TrustedScriptURL];
  for (let i = 0; i < literalClasses.length; i++) {
    const Ctor = literalClasses[i];
    // Trusted Types: `fromLiteral(templateStringsArray)` (a template literal without substitutions).
    defineProperty(Ctor, 'fromLiteral', {
      __proto__: null,
      value: function fromLiteral(templateStringsArray) {
        if (typeof templateStringsArray !== 'object' || templateStringsArray === null || !isFrozen(templateStringsArray)
            || !isArray(templateStringsArray.raw) || templateStringsArray.length !== 1) {
          throw new TypeError_(`Failed to execute 'fromLiteral' on '${Ctor.name}': the argument is not a template literal without substitutions.`);
        }
        const raw = String_(templateStringsArray[0]);
        return makeTrusted(Ctor, Ctor === TrustedHTML ? native.normalizeHtml(raw) : raw);
      },
      writable: true, configurable: true,
    });
  }

  // The interface has no public attributes. Its internal slots are captured
  // when a policy returns, independently of later edits to that dictionary.
  class TrustedHTMLParserOptions {
    constructor() { throw illegal(); }
  }
  defineProperty(TrustedHTMLParserOptions.prototype, symbolToStringTag, { __proto__: null, value: 'TrustedHTMLParserOptions', configurable: true });

  const TrustedTypePolicy = class TrustedTypePolicy {
    constructor() { throw illegal(); }
    get name() { return policyOf(this, 'name').name; }
    createHTML(input, ...args) {
      const p = policyOf(this, 'createHTML');
      if (arguments.length < 1) throw new TypeError_("Failed to execute 'createHTML' on 'TrustedTypePolicy': 1 argument required, but only 0 present.");
      return create(p, TrustedHTML, 'createHTML', input, args);
    }
    createScript(input, ...args) {
      const p = policyOf(this, 'createScript');
      if (arguments.length < 1) throw new TypeError_("Failed to execute 'createScript' on 'TrustedTypePolicy': 1 argument required, but only 0 present.");
      return create(p, TrustedScript, 'createScript', input, args);
    }
    createScriptURL(input, ...args) {
      const p = policyOf(this, 'createScriptURL');
      if (arguments.length < 1) throw new TypeError_("Failed to execute 'createScriptURL' on 'TrustedTypePolicy': 1 argument required, but only 0 present.");
      return create(p, TrustedScriptURL, 'createScriptURL', input, args);
    }
  };
  makeEnumerable(TrustedTypePolicy.prototype, ['name', 'createHTML', 'createScript', 'createScriptURL']);
  if (native.windowRealm) {
    defineProperty(TrustedTypePolicy.prototype, 'createParserOptions', {
      __proto__: null,
      value: function createParserOptions(options = {}, ...args) {
        return native.createParserOptions(this, options, args);
      },
      writable: true, configurable: true, enumerable: true,
    });
  }
  defineProperty(TrustedTypePolicy.prototype, symbolToStringTag, { __proto__: null, value: 'TrustedTypePolicy', configurable: true });
  // A policy's `{name, options}`, held in the hidden slot of the host object `createPolicy` made.
  function policyOf(self, what) {
    const p = native.policyData(self);
    if (p === undefined) throw new TypeError_(`Failed to execute '${what}' on 'TrustedTypePolicy': Illegal invocation`);
    return p;
  }
  // "Get Trusted Type policy value" and "create a Trusted Type".
  function policyValue(policy, method, input, args, throwIfMissing) {
    const fn = policy.options[method];
    if (fn === undefined || fn === null) {
      if (throwIfMissing) throw new TypeError_(`Failed to execute '${method}' on 'TrustedTypePolicy': Policy ${policy.name}'s TrustedTypePolicyOptions did not specify a '${method}' member.`);
      return null;
    }
    const callArgs = [String_(input)];
    for (let i = 0; i < args.length; i++) append(callArgs, args[i]);
    return apply(fn, undefined, callArgs);
  }
  function create(policy, Ctor, method, input, args) {
    const value = policyValue(policy, method, input, args, true);
    return makeTrusted(Ctor, value === null || value === undefined ? '' : String_(value));
  }

  // TrustedTypePolicyOptions: callbacks read once, at creation.
  function options(value) {
    if (value === undefined || value === null) return { __proto__: null };
    if (typeof value !== 'object' && typeof value !== 'function') {
      throw new TypeError_("Failed to execute 'createPolicy' on 'TrustedTypePolicyFactory': The provided value is not of type 'TrustedTypePolicyOptions'.");
    }
    const out = { __proto__: null };
    const callbackNames = ['createHTML', 'createParserOptions', 'createScript', 'createScriptURL'];
    for (let i = 0; i < callbackNames.length; i++) {
      const key = callbackNames[i];
      const fn = value[key];
      if (fn !== undefined && fn !== null && typeof fn !== 'function') {
        throw new TypeError_(`Failed to execute 'createPolicy' on 'TrustedTypePolicyFactory': The '${key}' property is not a function.`);
      }
      out[key] = fn ?? undefined;
    }
    return out;
  }

  // The names created so far, as own properties of a prototype-less object (no lookup reaches anything the page can edit).
  const createdNames = { __proto__: null };
  let defaultPolicy = null;
  let defaultParserCallback;
  let emptyHTML = null;
  let emptyScript = null;
  const TrustedTypePolicyFactory = class TrustedTypePolicyFactory {
    constructor(token = undefined) { if (token !== ILLEGAL) throw illegal(); }
    createPolicy(policyName, policyOptions = undefined) {
      self_(this, 'createPolicy');
      if (arguments.length < 1) throw new TypeError_("Failed to execute 'createPolicy' on 'TrustedTypePolicyFactory': 1 argument required, but only 0 present.");
      const name = String_(policyName);
      const callbacks = options(policyOptions);
      // CSP "Should Trusted Type policy creation be blocked by Content Security Policy?", decided natively (it also
      // reports the violations).
      const blocked = native.policyCreationBlocked(name, createdNames[name] === true);
      if (blocked) {
        throw new TypeError_(`Failed to execute 'createPolicy' on 'TrustedTypePolicyFactory': Policy "${name}" disallowed.`);
      }
      // The default policy exists once, whether or not a `trusted-types` directive restricts names.
      if (name === 'default' && defaultPolicy !== null) {
        throw new TypeError_('Failed to execute \'createPolicy\' on \'TrustedTypePolicyFactory\': Policy "default" already exists.');
      }
      const callback = callbacks.createParserOptions;
      // `input` is the converted options dictionary (native.createParserOptions): `runScripts` and
      // a `sanitizer` Sanitizer when the caller gave one.
      const createOptions = (input, args) => {
        if (callback === undefined) throw new TypeError_('This policy does not define createParserOptions');
        const callArgs = [input];
        for (let i = 0; i < args.length; i++) append(callArgs, args[i]);
        const result = apply(callback, undefined, callArgs);
        if (result === null || result === undefined) throw new TypeError_('Expected parser options from policy');
        return result;
      };
      const policy = native.makeValue('policy', TrustedTypePolicy.prototype, createOptions, TrustedHTMLParserOptions.prototype,
        { __proto__: null, name, options: callbacks });
      defineProperty(policy, symbolToStringTag, { __proto__: null, value: 'TrustedTypePolicy', configurable: true });
      createdNames[name] = true;
      if (name === 'default') {
        defaultPolicy = policy;
        defaultParserCallback = callback;
      }
      return policy;
    }
    isHTML(value) {
      self_(this, 'isHTML');
      if (arguments.length < 1) throw new TypeError_("Failed to execute 'isHTML' on 'TrustedTypePolicyFactory': 1 argument required, but only 0 present.");
      return native.trustedText('html', value) !== null;
    }
    isScript(value) {
      self_(this, 'isScript');
      if (arguments.length < 1) throw new TypeError_("Failed to execute 'isScript' on 'TrustedTypePolicyFactory': 1 argument required, but only 0 present.");
      return native.trustedText('script', value) !== null;
    }
    isScriptURL(value) {
      self_(this, 'isScriptURL');
      if (arguments.length < 1) throw new TypeError_("Failed to execute 'isScriptURL' on 'TrustedTypePolicyFactory': 1 argument required, but only 0 present.");
      return native.trustedText('scriptURL', value) !== null;
    }
    get emptyHTML() { self_(this, 'emptyHTML'); return emptyHTML ??= freeze(makeTrusted(TrustedHTML, '')); }
    get emptyScript() { self_(this, 'emptyScript'); return emptyScript ??= freeze(makeTrusted(TrustedScript, '')); }
    get defaultPolicy() { self_(this, 'defaultPolicy'); return defaultPolicy; }
    getAttributeType(tagName, attribute, elementNs = '', attrNs = '') {
      self_(this, 'getAttributeType');
      if (arguments.length < 2) throw new TypeError_(`Failed to execute 'getAttributeType' on 'TrustedTypePolicyFactory': 2 arguments required, but only ${arguments.length} present.`);
      return attributeType(lower(tagName), lower(attribute), nsOf(elementNs), nsOf(attrNs));
    }
    getPropertyType(tagName, property, elementNs = '') {
      self_(this, 'getPropertyType');
      if (arguments.length < 2) throw new TypeError_(`Failed to execute 'getPropertyType' on 'TrustedTypePolicyFactory': 2 arguments required, but only ${arguments.length} present.`);
      return propertyType(lower(tagName), String_(property), nsOf(elementNs));
    }
  };
  makeEnumerable(TrustedTypePolicyFactory.prototype, [
    'createPolicy', 'isHTML', 'isScript', 'isScriptURL',
    'emptyHTML', 'emptyScript', 'defaultPolicy',
    'getAttributeType', 'getPropertyType',
  ]);
  defineProperty(TrustedTypePolicyFactory.prototype, symbolToStringTag, { __proto__: null, value: 'TrustedTypePolicyFactory', configurable: true });
  const factory = construct(TrustedTypePolicyFactory, [ILLEGAL], TrustedTypePolicyFactory);
  const lower = (value) => apply(strToLowerCase, String_(value), []);
  function self_(value, what) {
    if (value !== factory) throw new TypeError_(`Failed to execute '${what}' on 'TrustedTypePolicyFactory': Illegal invocation`);
  }

  const HTML_NS = 'http://www.w3.org/1999/xhtml';
  const SVG_NS = 'http://www.w3.org/2000/svg';
  const XLINK_NS = 'http://www.w3.org/1999/xlink';
  const MATHML_NS = 'http://www.w3.org/1998/Math/MathML';
  // An empty or null namespace is the HTML namespace for elements (the spec's default).
  const nsOf = ns => (ns === undefined || ns === null || ns === '' ? '' : String_(ns));
  // "Get Trusted Type data for attribute": event handler content attributes are TrustedScript;
  // the table: iframe srcdoc (TrustedHTML), HTML script src and SVG script href (TrustedScriptURL).
  function attributeType(tag, attribute, elementNs, attrNs) {
    const elNs = elementNs === '' ? HTML_NS : elementNs;
    // Event handler content attributes of an HTML, SVG or MathML element (not a foreign one's).
    if (attrNs === '' && (elNs === HTML_NS || elNs === SVG_NS || elNs === MATHML_NS) && native.isEventHandler(attribute)) return 'TrustedScript';
    if (elNs === HTML_NS && attrNs === '' && tag === 'iframe' && attribute === 'srcdoc') return 'TrustedHTML';
    if (elNs === HTML_NS && attrNs === '' && tag === 'script' && attribute === 'src') return 'TrustedScriptURL';
    if (elNs === SVG_NS && tag === 'script' && attribute === 'href' && (attrNs === '' || attrNs === XLINK_NS)) return 'TrustedScriptURL';
    return null;
  }
  // "Get Trusted Type data for property".
  function propertyType(tag, property, elementNs) {
    const elNs = elementNs === '' ? HTML_NS : elementNs;
    if (elNs === HTML_NS) {
      if (tag === 'iframe' && property === 'srcdoc') return 'TrustedHTML';
      if (tag === 'script' && (property === 'innerText' || property === 'textContent' || property === 'text')) return 'TrustedScript';
      if (tag === 'script' && property === 'src') return 'TrustedScriptURL';
    }
    if (property === 'innerHTML' || property === 'outerHTML') return 'TrustedHTML';
    return null;
  }

  // CSP violation reports (CSP 3 "report a violation", for the Trusted Types directives only):
  // a SecurityPolicyViolationEvent fired at the document (the worker global in a worker), in a
  // task, bubbling and composed.
  const violationFields = ['documentURI', 'referrer', 'blockedURI', 'effectiveDirective', 'violatedDirective',
    'originalPolicy', 'sourceFile', 'sample', 'disposition', 'statusCode', 'lineNumber', 'columnNumber',
    'evalHash', 'urlHash'];
  const violationData = newWeakMap();
  class SecurityPolicyViolationEvent extends EventBase {
    // IDL `constructor(DOMString type, optional SecurityPolicyViolationEventInit eventInitDict = {})`: length 1.
    constructor(type, init = {}) {
      if (arguments.length < 1) throw new TypeError_("Failed to construct 'SecurityPolicyViolationEvent': 1 argument required, but only 0 present.");
      super(type, init);
      const i = init ?? {};
      const d = {};
      for (let n = 0; n < violationFields.length; n++) {
        const f = violationFields[n];
        // `unsigned short statusCode`, `unsigned long lineNumber` and `columnNumber`.
        if (f === 'statusCode') d[f] = (+(i[f] ?? 0) >>> 0) & 0xffff;
        else if (f === 'lineNumber' || f === 'columnNumber') d[f] = +(i[f] ?? 0) >>> 0;
        else if (f === 'disposition') d[f] = i[f] === 'report' ? 'report' : 'enforce';
        else d[f] = i[f] === undefined ? '' : String_(i[f]);
      }
      weakMapSet(violationData, this, d);
      defineProperty(this, symbolToStringTag, { __proto__: null, value: 'SecurityPolicyViolationEvent', configurable: true });
    }
  }
  for (let n = 0; n < violationFields.length; n++) {
    const f = violationFields[n];
    // A computed-key accessor is named `get <f>` (the WebIDL attribute getter name), as a plain `get() {}` is not;
    // taken with the pristine getOwnPropertyDescriptor.
    defineProperty(SecurityPolicyViolationEvent.prototype, f, {
      __proto__: null,
      get: getOwnPropertyDescriptor({
        get [f]() {
          const d = weakMapGet(violationData, this);
          if (d === undefined) throw new TypeError_(`Illegal invocation: SecurityPolicyViolationEvent.${f}`);
          return d[f];
        },
      }, f).get,
      enumerable: true, configurable: true,
    });
  }
  defineProperty(SecurityPolicyViolationEvent.prototype, symbolToStringTag, { __proto__: null, value: 'SecurityPolicyViolationEvent', configurable: true });
  const setTimeoutFn = pristineSetTimeout ?? global.setTimeout;
  // The event and the delivery of one violation of a Trusted Types directive. Called by the natives that decide it
  // (trusted_types.rs): the verdict is theirs and never waits on this.
  function report(text, reportOnly, meta, directive, blockedURI, sample) {
    const target = typeof global.document === 'object' && global.document !== null ? global.document : global;
    // What script can edit (a getter the page replaced) may fail the event's fields; it does not stop the report.
    const read = (f) => { try { return String_(f() ?? ''); } catch (_) { return ''; } };
    const init = {
      bubbles: true, composed: true,
      // CSP3 "strip URL for use in reports", natively: a document's own URL (no fragment, no credentials); a worker's
      // global location, which only the script can name, goes through the same strip.
      documentURI: native.documentURI(target === global ? read(() => global.location?.href) : ''),
      referrer: target === global ? '' : read(() => target.referrer),
      blockedURI, effectiveDirective: directive, violatedDirective: directive,
      originalPolicy: text, sample: String_(sample),
      disposition: reportOnly ? 'report' : 'enforce', statusCode: 0,
    };
    // Where the violating operation ran (the page script on the stack now), none without one.
    const location = native.sourceLocation();
    if (location !== null) {
      init.sourceFile = location[0];
      init.lineNumber = location[1];
      init.columnNumber = location[2];
    }
    // The event, then (same task) the policy's report-uri / report-to delivery: a listener or a patched
    // dispatchEvent that throws does not stop the delivery.
    apply(setTimeoutFn, global, [() => {
      try {
        fire(target, new SecurityPolicyViolationEvent('securitypolicyviolation', init));
      } finally {
        native.deliverReport(text, reportOnly, meta, directive, blockedURI, init.sample);
      }
    }, 0]);
  }

  const exports = {
    TrustedHTML, TrustedScript, TrustedScriptURL, TrustedHTMLParserOptions, TrustedTypePolicy, TrustedTypePolicyFactory, SecurityPolicyViolationEvent,
    // Constructs the SecurityPolicyViolationEvent for native dispatch (so no JS frame sits on
    // the stack during dispatch, allowing microtask checkpoints between listeners in shadow trees).
    makeViolationEvent(init) {
      const doc = typeof global.document === 'object' && global.document !== null ? global.document : null;
      const full = {
        bubbles: true, composed: true,
        documentURI: native.documentURI(doc === null ? String_(global.location?.href ?? '') : ''),
        referrer: doc === null ? '' : String_(doc.referrer ?? ''),
      };
      const names = keys(init);
      for (let n = 0; n < names.length; n++) full[names[n]] = init[names[n]];
      return new SecurityPolicyViolationEvent('securitypolicyviolation', full);
    },
    // A violation of another directive (csp.rs, already in its own task): fired at `target` (a
    // connected element), else the document, else the global (a worker).
    dispatchViolation(target, init) {
      const doc = typeof global.document === 'object' && global.document !== null ? global.document : null;
      const at = target ?? doc ?? global;
      const full = {
        bubbles: true, composed: true,
        documentURI: native.documentURI(doc === null ? String_(global.location?.href ?? '') : ''),
        referrer: doc === null ? '' : String_(doc.referrer ?? ''),
      };
      const names = keys(init);
      for (let n = 0; n < names.length; n++) full[names[n]] = init[names[n]];
      fire(at, new SecurityPolicyViolationEvent('securitypolicyviolation', full));
    },
    defaultParserOptions(runScripts, sink, sanitizer) {
      const callback = defaultParserCallback;
      if (callback === undefined) return undefined;
      const input = { runScripts };
      if (sanitizer !== undefined) input.sanitizer = sanitizer;
      const result = callback(input, 'TrustedHTMLParserOptions', sink);
      if (result === null || result === undefined) return null;
      return result;
    },
    reportViolation: report,
    trustedTypes: factory,
    // The default policy's value for a sink, called with the trusted type's name and the sink
    // ("get Trusted Type compliant string"); undefined without a default policy, null when it
    // has no such member. The caller (trusted_types.rs) turns the value into the verdict.
    callDefaultPolicy(method, input, typeName, sink) {
      if (defaultPolicy === null) return undefined;
      return policyValue(native.policyData(defaultPolicy), method, input, [typeName, sink], false);
    },
  };
  // eval and Function go through hooks the natives make (JSC patch 0035; a no-op without it).
  native.installCompileHooks(EvalError_);
  return exports;
})
