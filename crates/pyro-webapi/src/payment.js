// The Payment Request API (https://www.w3.org/TR/payment-request/): PaymentRequest, PaymentResponse,
// PaymentRequestUpdateEvent and PaymentMethodChangeEvent, and the one payment method the engine serves
// itself, Secure Payment Confirmation (https://www.w3.org/TR/secure-payment-confirmation/).
//
// A headless browser has no payment handler and no payment sheet. So `show()` of a request whose methods
// no handler serves is rejected with NotSupportedError, as Chrome does with no handlers installed, and
// `canMakePayment()` / `hasEnrolledInstrument()` resolve false for it.
// The shipping and payer events are what a payment sheet raises; with none, none is fired, so
// `updateWith()` only ever sees events a page made itself, which the spec has it refuse.
(function (native) {
  'use strict';
  const token = Symbol('pyro');
  const O = Object, PromiseC = Promise, TypeErrorC = TypeError, RangeErrorC = RangeError, DOMExceptionC = DOMException;
  const apply = Reflect.apply, define = O.defineProperty, get = O.getOwnPropertyDescriptor;
  const U8 = Uint8Array, EventC = Event, EventTargetC = EventTarget, JSONC = JSON, URLC = URL, RegExpC = RegExp;
  const ImageC = Image, createBitmap = createImageBitmap, AbortControllerC = AbortController;
  const setTimeoutC = setTimeout, clearTimeoutC = clearTimeout, btoaC = btoa;
  const cryptoC = crypto, randomUUID = crypto.randomUUID;
  const abByteLength = get(ArrayBuffer.prototype, 'byteLength').get;
  const addListener = EventTarget.prototype.addEventListener;
  const regexTest = RegExpC.prototype.test;

  const reject = (e) => PromiseC.reject(e);
  const dom = (message, name) => new DOMExceptionC(message, name);
  const illegal = (name) => new TypeErrorC(`Failed to construct '${name}': Illegal constructor`);
  const isObject = (v) => v !== null && (typeof v === 'object' || typeof v === 'function');
  const task = (f) => native.postTask(f);
  const matches = (re, s) => apply(regexTest, re, [s]);

  // ---- WebIDL conversions -------------------------------------------------------------------------
  // Chrome bounds a string of the request at 1024 code units and a list at 1024 entries: a TypeError, not a
  // crash or a slow request (payment-request-constructor-thcrash).
  const MAX_STRING = 1024, MAX_LIST = 1024, MAX_URL = 1 << 21;
  const str = (v, what, cap = MAX_STRING) => {
    if (typeof v === 'symbol') throw new TypeErrorC(`${what}: Cannot convert a Symbol value to a string`);
    const s = `${v}`;
    if (s.length > cap) throw new TypeErrorC(`${what}: The string is too long.`);
    return s;
  };
  const usv = (v, what, cap) => { const s = str(v, what, cap); return typeof s.toWellFormed === 'function' ? s.toWellFormed() : s; };
  const dictionary = (v, what) => {
    if (v === undefined || v === null) return {};
    if (!isObject(v)) throw new TypeErrorC(`${what}: The provided value is not of type dictionary.`);
    return v;
  };
  // A dictionary member that is itself a required dictionary: undefined and null are not one.
  const requiredDict = (v, what) => {
    if (!isObject(v)) throw new TypeErrorC(`${what}: The provided value is not of type dictionary.`);
    return v;
  };
  const required = (d, name, what) => {
    const v = d[name];
    if (v === undefined) throw new TypeErrorC(`${what}: required member ${name} is undefined.`);
    return v;
  };
  const sequence = (v, convert, what) => {
    if (!isObject(v) || typeof v[Symbol.iterator] !== 'function') throw new TypeErrorC(`${what}: The provided value cannot be converted to a sequence.`);
    const out = [];
    for (const item of v) {
      if (out.length >= MAX_LIST) throw new TypeErrorC(`${what}: The list is too long.`);
      out.push(convert(item));
    }
    return out;
  };
  const enumOf = (v, values, name, what) => {
    const s = `${v}`;
    if (!values.includes(s)) throw new TypeErrorC(`${what}: The provided value '${s}' is not a valid enum value of type ${name}.`);
    return s;
  };
  // BufferSource (not shared): a copy of its bytes.
  const bufferSource = (v, what) => {
    let buffer = v, offset = 0, length;
    if (ArrayBuffer.isView(v)) { buffer = v.buffer; offset = v.byteOffset; length = v.byteLength; }
    let size;
    try { size = apply(abByteLength, buffer, []); } catch { size = -1; }
    if (size < 0) throw new TypeErrorC(`${what}: The provided value is not of type 'BufferSource'.`);
    return new U8(buffer, offset, length ?? size).slice();
  };

  // ---- payment method identifiers, amounts ---------------------------------------------------------
  // A standardized identifier is lowercase words joined by hyphens, each word starting with a letter.
  const STANDARDIZED = new RegExpC('^[a-z]+[0-9a-z]*(-[a-z]+[0-9a-z]*)*$');
  const CURRENCY = new RegExpC('^[A-Za-z]{3}$');
  const DECIMAL = new RegExpC('^-?[0-9]+(\\.[0-9]+)?$');
  const SPC = 'secure-payment-confirmation';

  // "Validate a payment method identifier": a standardized one, or an absolute https URL without
  // credentials. What it returns is what two identifiers are compared by.
  function validatePMI(identifier) {
    if (matches(STANDARDIZED, identifier)) return identifier;
    let url;
    try { url = new URLC(identifier); } catch { throw new RangeErrorC(`"${identifier}" is not a valid payment method identifier.`); }
    if (url.protocol !== 'https:' || url.username !== '' || url.password !== '') {
      throw new RangeErrorC(`"${identifier}" is not a valid payment method identifier.`);
    }
    return url.href;
  }
  // The JSON text of a `data` member (an object); a cycle or a BigInt is the TypeError JSON throws.
  function serializeData(data, what) {
    if (data === undefined) return undefined;
    if (!isObject(data)) throw new TypeErrorC(`${what}: The provided value is not of type 'object'.`);
    return JSONC.stringify(data);
  }
  function methodData(v) {
    const what = "Failed to construct 'PaymentRequest': PaymentMethodData";
    const d = requiredDict(v, what);
    const identifier = str(required(d, 'supportedMethods', what), what);
    const data = d.data;
    return { identifier, data, dataText: serializeData(data, what) };
  }
  // PaymentCurrencyAmount, checked and canonicalized: the currency is a three-letter code (RangeError),
  // the value a decimal (TypeError), and a total may not be negative.
  function amountOf(v, what, allowNegative, check = true) {
    const d = requiredDict(v, what);
    const currency = str(required(d, 'currency', what), what);
    const value = str(required(d, 'value', what), what);
    return check ? checkAmount({ currency, value }, what, allowNegative) : { currency, value };
  }
  function checkAmount(amount, what, allowNegative) {
    if (!matches(CURRENCY, amount.currency)) throw new RangeErrorC(`${what}: The currency code is not well formed.`);
    if (!matches(DECIMAL, amount.value)) throw new TypeErrorC(`${what}: The amount value is not a valid decimal monetary value.`);
    if (!allowNegative && amount.value[0] === '-') throw new TypeErrorC(`${what}: The total amount must not be negative.`);
    return { currency: amount.currency.toUpperCase(), value: amount.value };
  }
  function paymentItem(v, what, allowNegative) {
    const d = requiredDict(v, what);
    const amount = required(d, 'amount', what);
    const label = usv(required(d, 'label', what), what);
    return { label, amount: amountOf(amount, what, allowNegative), pending: !!d.pending };
  }
  function shippingOption(v) {
    const what = "Failed to construct 'PaymentRequest': PaymentShippingOption";
    const d = requiredDict(v, what);
    const amount = required(d, 'amount', what);
    const id = str(required(d, 'id', what), what);
    const label = usv(required(d, 'label', what), what);
    // Checked in the constructor, and only when shipping is requested.
    return { id, label, amount: amountOf(amount, what, true, false), selected: !!d.selected };
  }
  function modifier(v) {
    const what = "Failed to construct 'PaymentRequest': PaymentDetailsModifier";
    const d = requiredDict(v, what);
    const out = { identifier: str(required(d, 'supportedMethods', what), what) };
    if (d.additionalDisplayItems !== undefined) out.additionalDisplayItems = sequence(d.additionalDisplayItems, (i) => paymentItem(i, what, true), what);
    out.dataText = serializeData(d.data, what);
    if (d.total !== undefined) out.total = paymentItem(d.total, what, false);
    return out;
  }
  // PaymentDetailsInit (`init`) or PaymentDetailsUpdate: the members converted, in WebIDL's order.
  function detailsOf(v, what, init) {
    const d = requiredDict(v, what);
    const out = {};
    if (d.displayItems !== undefined) out.displayItems = sequence(d.displayItems, (i) => paymentItem(i, what, true), what);
    if (init && d.id !== undefined) out.id = str(d.id, what);
    if (d.modifiers !== undefined) out.modifiers = sequence(d.modifiers, modifier, what);
    if (d.shippingOptions !== undefined) out.shippingOptions = sequence(d.shippingOptions, shippingOption, what);
    if (init) out.total = paymentItem(required(d, 'total', what), what, false);
    else if (d.total !== undefined) out.total = paymentItem(d.total, what, false);
    return out;
  }
  const SHIPPING_TYPES = ['shipping', 'delivery', 'pickup'];
  function optionsOf(v) {
    const what = "Failed to construct 'PaymentRequest': PaymentOptions";
    const d = dictionary(v, what);
    return {
      requestPayerEmail: !!d.requestPayerEmail,
      requestPayerName: !!d.requestPayerName,
      requestPayerPhone: !!d.requestPayerPhone,
      requestShipping: !!d.requestShipping,
      shippingType: d.shippingType === undefined ? 'shipping' : enumOf(d.shippingType, SHIPPING_TYPES, 'PaymentShippingType', what),
    };
  }

  // ---- PaymentRequest ------------------------------------------------------------------------------
  const requests = new WeakMap(), responses = new WeakMap(), updates = new WeakMap(), changes = new WeakMap();
  const state = (map, self) => {
    const s = map.get(self);
    if (s === undefined) throw new TypeErrorC('Illegal invocation');
    return s;
  };

  // The constructor's steps once the arguments are converted: the identifiers, the SPC method data, the
  // shipping options.
  function construct(methods, details, options) {
    if (methods.length === 0) throw new TypeErrorC("Failed to construct 'PaymentRequest': At least one payment method is required.");
    const seen = new Set();
    for (const m of methods) {
      const pmi = validatePMI(m.identifier);
      if (seen.has(pmi)) throw new RangeErrorC(`Failed to construct 'PaymentRequest': Duplicate payment method "${m.identifier}".`);
      seen.add(pmi);
    }
    for (const m of details.modifiers || []) validatePMI(m.identifier);
    const spc = null;
    // Shipping options count only when shipping is requested: duplicates are refused, and the last
    // option marked selected is the request's `shippingOption`.
    let selected = null;
    if (options.requestShipping && details.shippingOptions) {
      const ids = new Set();
      for (const o of details.shippingOptions) {
        o.amount = checkAmount(o.amount, "Failed to construct 'PaymentRequest': PaymentShippingOption", true);
        if (ids.has(o.id)) throw new TypeErrorC("Failed to construct 'PaymentRequest': Duplicate shipping option id.");
        ids.add(o.id);
        if (o.selected) selected = o.id;
      }
    }
    return { spc, selected };
  }

  class PaymentRequest extends EventTargetC {
    constructor(methodDataInit, detailsInit) {
      if (arguments.length < 2) throw new TypeErrorC(`Failed to construct 'PaymentRequest': 2 arguments required, but only ${arguments.length} present.`);
      const methods = sequence(methodDataInit, methodData, "Failed to construct 'PaymentRequest': methodData");
      const details = detailsOf(detailsInit, "Failed to construct 'PaymentRequest': PaymentDetailsInit", true);
      const options = optionsOf(arguments[2]);
      if (!native.policy('payment')) {
        throw dom("Failed to construct 'PaymentRequest': The 'payment' feature is not allowed by permissions policy in this document.", 'SecurityError');
      }
      const { spc, selected } = construct(methods, details, options);
      super();
      requests.set(this, {
        id: details.id !== undefined ? details.id : apply(randomUUID, cryptoC, []),
        methods, details, spc,
        shippingOption: selected,
        shippingType: options.requestShipping ? options.shippingType : null,
        // 'created', 'interactive' or 'closed'
        phase: 'created',
        accept: null,
        controller: null,
        holdsShowing: false,
      });
    }
    get id() { return state(requests, this).id; }
    get shippingAddress() { state(requests, this); return null; }
    get shippingOption() { return state(requests, this).shippingOption; }
    get shippingType() { return state(requests, this).shippingType; }
    show(detailsPromise) {
      try {
        const r = state(requests, this);
        if (!native.active()) throw dom('The document is not active.', 'InvalidStateError');
        if (!native.policy('payment')) throw dom("The 'payment' feature is not allowed by permissions policy in this document.", 'SecurityError');
        if (native.hidden()) throw dom('A payment request cannot be shown from a hidden document.', 'AbortError');
        if (!native.activation()) throw dom('Must be handling a user gesture to show a payment request.', 'SecurityError');
        if (r.phase !== 'created') throw dom('The payment request was already shown: show() can be called once.', 'InvalidStateError');
        native.consume();
        // One payment sheet at a time in the browser context, whichever frame shows it.
        if (!native.claim()) throw dom('Another payment request is already showing.', 'AbortError');
        r.holdsShowing = true;
        r.phase = 'interactive';
        let settle;
        const accepted = new PromiseC((resolve, rejectAccept) => { settle = { resolve, reject: rejectAccept }; });
        r.accept = settle;
        if (detailsPromise !== undefined) {
          // show(detailsPromise): what the merchant resolves it with updates the details before the user
          // agent goes on; a rejection, or an update that is not valid, aborts the request with it.
          PromiseC.resolve(detailsPromise).then((update) => {
            if (r.phase !== 'interactive') return;
            const next = detailsOf(update, "Failed to execute 'show' on 'PaymentRequest': PaymentDetailsUpdate", false);
            if (next.total) r.details.total = next.total;
            for (const k of ['displayItems', 'shippingOptions', 'modifiers']) if (next[k]) r.details[k] = next[k];
            proceed(r);
          }).catch((reason) => close(r, reason === undefined ? dom('The update promise was rejected.', 'AbortError') : reason));
        } else {
          // Consulting the payment handlers is a task of its own, so an abort() made right after show()
          // still finds the request interactive.
          task(() => proceed(r));
        }
        return accepted;
      } catch (e) { return reject(e); }
    }
    abort() {
      try {
        const r = state(requests, this);
        if (!native.active()) throw dom('The document is not active.', 'InvalidStateError');
        if (r.phase !== 'interactive') throw dom('The payment request is not being shown.', 'InvalidStateError');
        close(r, dom('The payment request was aborted.', 'AbortError'));
        return PromiseC.resolve();
      } catch (e) { return reject(e); }
    }
    canMakePayment() { return canPay(this); }
    hasEnrolledInstrument() { return canPay(this); }
  }

  // canMakePayment() and hasEnrolledInstrument(). No payment handler is installed, so no payment can be made:
  // false, as Chrome answers a request none of whose methods a handler serves.
  function canPay(self) {
    try {
      const r = state(requests, self);
      if (!native.active()) throw dom('The document is not active.', 'InvalidStateError');
      if (r.phase !== 'created') throw dom('The payment request is not in the created state.', 'InvalidStateError');
      return PromiseC.resolve(false);
    } catch (e) { return reject(e); }
  }

  // Ends an interactive request without a payment: the promise show() returned rejects with `error`, the
  // request is closed and the "showing" flag goes.
  function close(r, error) {
    if (r.phase !== 'interactive') return;
    const settle = r.accept;
    r.accept = null;
    r.phase = 'closed';
    if (r.controller !== null) { r.controller.abort(); r.controller = null; }
    release(r);
    settle.reject(error);
  }
  function release(r) {
    if (r.holdsShowing) { r.holdsShowing = false; native.release(); }
  }

  // The user agent's turn after show(): no payment handler is installed, so no request can be served.
  function proceed(r) {
    if (r.phase !== 'interactive') return;
    close(r, dom(`The payment method "${r.methods[0].identifier}" is not supported.`, 'NotSupportedError'));
  }

  // ---- PaymentResponse -----------------------------------------------------------------------------
  class PaymentResponse extends EventTargetC {
    constructor(t, r, credential) {
      if (t !== token) throw illegal('PaymentResponse');
      super();
      responses.set(this, { r, credential, completed: false });
    }
    get requestId() { return state(responses, this).r.id; }
    get methodName() { state(responses, this); return SPC; }
    get details() { return state(responses, this).credential; }
    get shippingAddress() { state(responses, this); return null; }
    get shippingOption() { state(responses, this); return null; }
    get payerName() { state(responses, this); return null; }
    get payerEmail() { state(responses, this); return null; }
    get payerPhone() { state(responses, this); return null; }
    toJSON() {
      const s = state(responses, this);
      return { requestId: s.r.id, methodName: SPC, details: s.credential, shippingAddress: null, shippingOption: null, payerName: null, payerEmail: null, payerPhone: null };
    }
    retry(errorFields) {
      try {
        const s = state(responses, this);
        if (!native.active()) throw dom('The document is not active.', 'InvalidStateError');
        if (s.completed) throw dom('The payment response is already completed.', 'InvalidStateError');
        dictionary(errorFields, "Failed to execute 'retry' on 'PaymentResponse': PaymentValidationErrors");
        // A retry shows the payment sheet again; a Secure Payment Confirmation transaction has none.
        throw dom('A Secure Payment Confirmation transaction cannot be retried.', 'NotSupportedError');
      } catch (e) { return reject(e); }
    }
    complete(result) {
      try {
        const s = state(responses, this);
        if (!native.active()) throw dom('The document is not active.', 'InvalidStateError');
        if (result !== undefined) enumOf(result, ['unknown', 'success', 'fail'], 'PaymentComplete', "Failed to execute 'complete' on 'PaymentResponse'");
        if (s.completed) throw dom('The payment response is already completed.', 'InvalidStateError');
        s.completed = true;
        release(s.r);
        return PromiseC.resolve();
      } catch (e) { return reject(e); }
    }
  }

  // ---- events --------------------------------------------------------------------------------------
  class PaymentRequestUpdateEvent extends EventC {
    constructor(type, eventInitDict = {}) {
      if (arguments.length < 1) throw new TypeErrorC("Failed to construct 'PaymentRequestUpdateEvent': 1 argument required, but only 0 present.");
      super(type, eventInitDict);
      updates.set(this, { waitForUpdate: false });
    }
    updateWith(detailsPromise) {
      const s = state(updates, this);
      if (arguments.length < 1) throw new TypeErrorC("Failed to execute 'updateWith' on 'PaymentRequestUpdateEvent': 1 argument required, but only 0 present.");
      // Only an event of the user agent's, being dispatched, can update a request, and only once.
      if (!this.isTrusted || this.eventPhase === 0 || s.waitForUpdate) {
        throw dom('updateWith() needs an event the user agent is dispatching, once.', 'InvalidStateError');
      }
      // The user agent raises these events from a payment sheet, and there is none here.
      throw dom('The event does not belong to a payment request being updated.', 'InvalidStateError');
    }
  }
  class PaymentMethodChangeEvent extends PaymentRequestUpdateEvent {
    constructor(type, eventInitDict = {}) {
      if (arguments.length < 1) throw new TypeErrorC("Failed to construct 'PaymentMethodChangeEvent': 1 argument required, but only 0 present.");
      const d = dictionary(eventInitDict, "Failed to construct 'PaymentMethodChangeEvent'");
      let methodDetails = null;
      if (d.methodDetails !== undefined && d.methodDetails !== null) {
        if (!isObject(d.methodDetails)) throw new TypeErrorC("Failed to construct 'PaymentMethodChangeEvent': methodDetails is not an object.");
        methodDetails = d.methodDetails;
      }
      const methodName = d.methodName === undefined ? '' : str(d.methodName, "Failed to construct 'PaymentMethodChangeEvent'", Infinity);
      super(type, eventInitDict);
      changes.set(this, { methodName, methodDetails });
    }
    get methodName() { return state(changes, this).methodName; }
    get methodDetails() { return state(changes, this).methodDetails; }
  }

  // ---- event handler attributes --------------------------------------------------------------------
  function handler(proto, type, owners) {
    const handlers = new WeakMap();
    define(proto, 'on' + type, { enumerable: true, configurable: true,
      get() { state(owners, this); return handlers.get(this)?.value ?? null; },
      set(v) {
        state(owners, this);
        const old = handlers.get(this);
        if (typeof v !== 'function') {
          if (old) { this.removeEventListener(type, old.fn); handlers.delete(this); }
        } else if (old) old.value = v;
        else {
          const entry = { value: v, fn: (e) => apply(entry.value, this, [e]) };
          handlers.set(this, entry);
          this.addEventListener(type, entry.fn);
        }
      } });
  }
  handler(PaymentRequest.prototype, 'shippingaddresschange', requests);
  handler(PaymentRequest.prototype, 'shippingoptionchange', requests);
  handler(PaymentRequest.prototype, 'paymentmethodchange', requests);
  handler(PaymentResponse.prototype, 'payerdetailchange', responses);

  for (const C of [PaymentRequest, PaymentResponse, PaymentRequestUpdateEvent, PaymentMethodChangeEvent]) {
    define(C.prototype, Symbol.toStringTag, { value: C.name, configurable: true });
    for (const k of O.getOwnPropertyNames(C.prototype)) {
      if (k === 'constructor') continue;
      const d = get(C.prototype, k);
      d.enumerable = true;
      define(C.prototype, k, d);
    }
  }
  // WebIDL lengths: optional arguments do not count.
  define(PaymentRequest, 'length', { value: 2, configurable: true });
  define(PaymentRequest.prototype.show, 'length', { value: 0, configurable: true });
  define(PaymentRequestUpdateEvent, 'length', { value: 1, configurable: true });
  define(PaymentMethodChangeEvent, 'length', { value: 1, configurable: true });
  define(PaymentResponse, 'length', { value: 0, configurable: true });
  define(PaymentResponse.prototype.retry, 'length', { value: 0, configurable: true });
  define(PaymentResponse.prototype.complete, 'length', { value: 0, configurable: true });

  return { PaymentRequest, PaymentResponse, PaymentRequestUpdateEvent, PaymentMethodChangeEvent };
});
