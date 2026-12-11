// The Payment Request API (https://www.w3.org/TR/payment-request/): PaymentRequest, PaymentResponse,
// PaymentRequestUpdateEvent and PaymentMethodChangeEvent, and the one payment method the engine serves
// itself, Secure Payment Confirmation (https://www.w3.org/TR/secure-payment-confirmation/).
//
// A headless browser has no payment handler and no payment sheet. So `show()` of a request whose methods
// no handler serves is rejected with NotSupportedError, as Chrome does with no handlers installed, and
// `canMakePayment()` / `hasEnrolledInstrument()` resolve false for it. A secure-payment-confirmation
// request is served here: its transaction is an assertion of a virtual authenticator's payment credential
// (native `spcAssert`, which builds the payment client data itself) and what the person at the confirmation dialog
// does is the embedder's automation (native.spcMode(), CDP `Page.setSPCTransactionMode`). With no
// automation mode nobody answers the dialog: the request waits for its timeout or abort().
// The shipping and payer events are what a payment sheet raises; with none, none is fired, so
// `updateWith()` only ever sees events a page made itself, which the spec has it refuse.
(function (native) {
  'use strict';
  const token = Symbol('pyro');
  const O = Object, PromiseC = Promise, TypeErrorC = TypeError, RangeErrorC = RangeError, DOMExceptionC = DOMException;
  const apply = Reflect.apply, define = O.defineProperty, get = O.getOwnPropertyDescriptor;
  const U8 = Uint8Array, EventC = Event, EventTargetC = EventTarget, JSONC = JSON, URLC = URL, RegExpC = RegExp;
  const ImageC = Image, createBitmap = createImageBitmap, AbortControllerC = AbortController;
  const setTimeoutC = setTimeout, clearTimeoutC = clearTimeout;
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
    const identifier = str(required(d, 'supportedMethods', what), what, MAX_URL);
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

  // ---- Secure Payment Confirmation payment method data --------------------------------------------
  // The spec's "steps to validate payment method data": a TypeError for a member that is missing or
  // malformed, a RangeError for credential IDs that cannot name a credential.
  const MAX_ID_BYTES = 1024, MAX_CHALLENGE_BYTES = 1024;
  const MAX_TIMEOUT = 3600000, DEFAULT_TIMEOUT = 300000, UNANSWERED_LIMIT = 60000;
  const MAX_TEXT = 1 << 16;
  const NOT_DOMAIN = new RegExpC('[^0-9A-Za-z._\\u0080-\\uffff-]');
  const IP_LIKE = new RegExpC('^[0-9.]+$');
  // A domain name (an rpId): no port, path or userinfo, and not an IP address.
  function validDomain(name) {
    if (name === '' || matches(NOT_DOMAIN, name)) return false;
    let url;
    try { url = new URLC('https://' + name + '/'); } catch { return false; }
    return url.hostname !== '' && !matches(IP_LIKE, url.hostname);
  }
  function parsedUrl(text, what) {
    try { return new URLC(text); } catch { throw new TypeErrorC(`${what}: '${text.length > 64 ? text.slice(0, 64) + '...' : text}' is not a valid URL.`); }
  }
  // An image of the dialog (the instrument icon, a payment entity logo): an https or data URL.
  function imageUrl(text, what) {
    const url = parsedUrl(text, what);
    if (url.protocol !== 'https:' && url.protocol !== 'data:') throw new TypeErrorC(`${what}: The URL is not secure.`);
    return text;
  }
  function spcData(data) {
    const what = "Failed to construct 'PaymentRequest': SecurePaymentConfirmationRequest";
    const d = requiredDict(data, what);
    const challenge = bufferSource(required(d, 'challenge', what), what);
    const credentialIds = sequence(required(d, 'credentialIds', what), (id) => {
      const bytes = bufferSource(id, what);
      if (bytes.length > MAX_ID_BYTES) throw new TypeErrorC(`${what}: A credential ID is too long.`);
      if (bytes.length === 0) throw new RangeErrorC(`${what}: A credential ID must not be empty.`);
      return bytes;
    }, what);
    if (credentialIds.length === 0) throw new RangeErrorC(`${what}: credentialIds must not be empty.`);
    if (challenge.length === 0 || challenge.length > MAX_CHALLENGE_BYTES) throw new TypeErrorC(`${what}: The challenge has an invalid length.`);
    const instrumentInit = requiredDict(required(d, 'instrument', what), what);
    const instrument = {
      displayName: usv(required(instrumentInit, 'displayName', what), what, MAX_TEXT),
      icon: usv(required(instrumentInit, 'icon', what), what, MAX_URL),
      iconMustBeShown: instrumentInit.iconMustBeShown === undefined ? true : !!instrumentInit.iconMustBeShown,
    };
    if (instrument.displayName === '') throw new TypeErrorC(`${what}: instrument.displayName must not be empty.`);
    if (instrument.icon === '') throw new TypeErrorC(`${what}: instrument.icon must not be empty.`);
    imageUrl(instrument.icon, what);
    if (instrumentInit.details !== undefined) {
      instrument.details = usv(instrumentInit.details, what, MAX_TEXT);
      if (instrument.details === '') throw new TypeErrorC(`${what}: instrument.details must not be empty.`);
    }
    const rpId = usv(required(d, 'rpId', what), what, MAX_TEXT);
    if (!validDomain(rpId)) throw new TypeErrorC(`${what}: rpId is not a valid domain.`);
    const out = { credentialIds, challenge, rpId, instrument, showOptOut: !!d.showOptOut };
    if (d.payeeOrigin !== undefined) {
      const url = parsedUrl(usv(d.payeeOrigin, what, MAX_TEXT), what);
      if (url.protocol !== 'https:') throw new TypeErrorC(`${what}: payeeOrigin must be a secure origin.`);
      out.payeeOrigin = url.origin;
    }
    if (d.payeeName !== undefined) {
      out.payeeName = usv(d.payeeName, what, MAX_TEXT);
      if (out.payeeName === '') throw new TypeErrorC(`${what}: payeeName must not be empty.`);
    }
    if (out.payeeOrigin === undefined && out.payeeName === undefined) throw new TypeErrorC(`${what}: One of payeeOrigin and payeeName is required.`);
    if (d.timeout !== undefined) {
      const t = (+d.timeout) >>> 0;
      out.timeout = t > MAX_TIMEOUT ? MAX_TIMEOUT : t;
    }
    if (d.paymentEntitiesLogos !== undefined) {
      out.logos = sequence(d.paymentEntitiesLogos, (item) => {
        const logo = requiredDict(item, what);
        const label = usv(required(logo, 'label', what), what, MAX_TEXT);
        const url = usv(required(logo, 'url', what), what, MAX_URL);
        if (url === '') throw new TypeErrorC(`${what}: A payment entity logo url must not be empty.`);
        imageUrl(url, what);
        if (label === '') throw new TypeErrorC(`${what}: A payment entity logo label must not be empty.`);
        return { url, label };
      }, what);
    }
    return out;
  }

  // ---- PaymentRequest ------------------------------------------------------------------------------
  const requests = new WeakMap(), responses = new WeakMap(), updates = new WeakMap(), changes = new WeakMap(), merchants = new WeakMap();
  const state = (map, self) => {
    const s = map.get(self);
    if (s === undefined) throw new TypeErrorC('Illegal invocation');
    return s;
  };

  function checkShippingOptions(shippingOptions, what) {
    const ids = new Set();
    let selected = null;
    for (const o of shippingOptions) {
      o.amount = checkAmount(o.amount, what, true);
      if (ids.has(o.id)) throw new TypeErrorC(`${what}: Duplicate shipping option id.`);
      ids.add(o.id);
      if (o.selected) selected = o.id;
    }
    return selected;
  }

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
    let spc = null;
    if (seen.has(SPC)) {
      // SPC is a request's only method: its transaction is not one a payment sheet can share.
      if (methods.length !== 1) throw new RangeErrorC("Failed to construct 'PaymentRequest': secure-payment-confirmation must be the only payment method.");
      // Its data are validated when the page gave some; a request without them is one no handler can serve.
      if (methods[0].data !== undefined) spc = spcData(methods[0].data);
    }
    // Shipping options count only when shipping is requested: duplicates are refused, and the last
    // option marked selected is the request's `shippingOption`.
    const selected = options.requestShipping && details.shippingOptions
      ? checkShippingOptions(details.shippingOptions, "Failed to construct 'PaymentRequest': PaymentShippingOption")
      : null;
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
        requestShipping: options.requestShipping,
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
        refuse(native.check());
        if (r.phase !== 'created') throw dom('The payment request was already shown: show() can be called once.', 'InvalidStateError');
        // The client takes the sheet: it checks all of the above again, spends the user activation, and holds the
        // one payment sheet a top-level page can show (for at most a minute, whichever script is running).
        refuse(native.claim());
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
            if (r.requestShipping && next.shippingOptions) {
              checkShippingOptions(next.shippingOptions, "Failed to execute 'show' on 'PaymentRequest': PaymentShippingOption");
            }
            if (next.total) r.details.total = next.total;
            for (const k of ['displayItems', 'shippingOptions', 'modifiers']) if (next[k]) r.details[k] = next[k];
            proceed(r);
          }, () => close(r, dom('The update promise was rejected.', 'AbortError')))
            .catch((e) => close(r, e));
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

  // canMakePayment() and hasEnrolledInstrument(). No payment handler is installed, so a request whose methods
  // handlers serve resolves false, as Chrome answers one with none; a Secure Payment Confirmation request
  // resolves true when one of its payment credentials is on an authenticator.
  function canPay(self) {
    try {
      const r = state(requests, self);
      if (!native.active()) throw dom('The document is not active.', 'InvalidStateError');
      if (r.phase !== 'created') throw dom('The payment request is not in the created state.', 'InvalidStateError');
      if (r.spc !== null) {
        return PromiseC.resolve(native.hasCredential(r.spc.rpId, r.spc.credentialIds));
      }
      const urls = [];
      for (const m of r.methods) {
        if (m.identifier.startsWith('https://')) urls.push(m.identifier);
      }
      if (urls.length > 0) {
        return new PromiseC((resolve) => native.fetchManifests(urls, () => resolve(false)));
      }
      return PromiseC.resolve(false);
    } catch (e) { return reject(e); }
  }

  // Throws the error a show() refusal code (native `check()` / `claim()`) stands for; '' is none.
  function refuse(code) {
    switch (code) {
      case '': return;
      case 'inactive': throw dom('The document is not active.', 'InvalidStateError');
      case 'policy': throw dom("The 'payment' feature is not allowed by permissions policy in this document.", 'SecurityError');
      case 'hidden': throw dom('A payment request cannot be shown from a hidden document.', 'AbortError');
      case 'activation': throw dom('Must be handling a user gesture to show a payment request.', 'SecurityError');
      default: throw dom('Another payment request is already showing.', 'AbortError');
    }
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

  // The user agent's turn after show(): a request no handler can serve is refused.
  function proceed(r) {
    if (r.phase !== 'interactive') return;
    if (r.spc === null) {
      close(r, dom(`The payment method "${r.methods[0].identifier}" is not supported.`, 'NotSupportedError'));
      return;
    }
    transaction(r).then(undefined, (e) => close(r, e));
  }

  // ---- Secure Payment Confirmation transaction ----------------------------------------------------
  // Whether the image at `url` loads and decodes. The dialog's images are fetched like an <img>'s
  // (image destination, img-src), and what cannot be decoded is refused as Chrome refuses it.
  function imageUsable(url) {
    return new PromiseC((resolve) => {
      const img = new ImageC();
      apply(addListener, img, ['load', () => { createBitmap(img).then(() => resolve(true), () => resolve(false)); }]);
      apply(addListener, img, ['error', () => resolve(false)]);
      img.src = url;
    });
  }
  const notAllowed = () => dom('The operation either timed out or was not allowed.', 'NotAllowedError');

  async function transaction(r) {
    const spc = r.spc;
    // With no automation answering the dialog (no mode), it is left up for a minute at most.
    const timeout = Math.min(spc.timeout === undefined ? DEFAULT_TIMEOUT : spc.timeout, UNANSWERED_LIMIT);
    const controller = new AbortControllerC();
    r.controller = controller;
    // The dialog's icon is downloaded before it is shown. An icon that cannot be used refuses the request unless
    // the page said it need not be shown (its logos that cannot be are shown without their image).
    let icon = spc.instrument.icon;
    if (!(await imageUsable(icon))) {
      if (spc.instrument.iconMustBeShown) throw dom('The payment instrument icon could not be downloaded or decoded.', 'NotSupportedError');
      icon = '';
    }
    if (r.phase !== 'interactive') return;
    // The dialog. Nobody answers it unless the embedder's automation does.
    const mode = native.spcMode();
    if (mode === 'autoReject') throw dom('The user rejected the payment confirmation.', 'AbortError');
    // The opt-out control exists only when the page asked for it; without it the automation has nothing to press
    // and the dialog stays up like any unanswered one.
    if (mode === 'autoOptOut' && spc.showOptOut) throw dom('The user opted out of Secure Payment Confirmation.', 'OptOutError');
    if (mode === 'autoChooseToAuthAnotherWay') throw notAllowed();
    // The request's own time limit; an abort() ends it too.
    let timer;
    const expired = new PromiseC((resolve, rejectExpired) => {
      timer = setTimeoutC(() => rejectExpired(notAllowed()), timeout);
      apply(addListener, controller.signal, ['abort', () => { clearTimeoutC(timer); resolve(null); }]);
    });
    try {
      if (mode !== 'autoAccept') { await expired; return; }
      // Accepted: the client asserts the payment credential. It builds the client data (the origin, the top-level
      // origin, `crossOrigin`) and holds the authenticator itself, from the fields this request validated; nothing
      // of this script's decides what is signed but the payment's own values.
      const logos = [];
      if (spc.logos !== undefined) for (const l of spc.logos) { const shown = await imageUsable(l.url); logos.push(shown ? l.url : '', l.label); }
      if (r.phase !== 'interactive') return;
      const total = r.details.total.amount;
      const credential = native.spcAssert(spc.rpId, spc.challenge, spc.credentialIds,
        spc.payeeOrigin === undefined ? null : spc.payeeOrigin, spc.payeeName === undefined ? null : spc.payeeName,
        total.currency, total.value, icon, spc.instrument.displayName, spc.instrument.details === undefined ? null : spc.instrument.details, logos);
      if (credential === null || r.phase !== 'interactive') return;
      // The request is closed once the user accepted; the sheet, and the "showing" flag with it, stays
      // until the page completes the response.
      const response = new PaymentResponse(token, r, credential);
      const settle = r.accept;
      r.accept = null;
      r.phase = 'closed';
      r.controller = null;
      settle.resolve(response);
    } finally {
      clearTimeoutC(timer);
    }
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
  class MerchantValidationEvent extends EventC {
    constructor(type, eventInitDict = {}) {
      if (arguments.length < 1) throw new TypeErrorC("Failed to construct 'MerchantValidationEvent': 1 argument required, but only 0 present.");
      const d = dictionary(eventInitDict, "Failed to construct 'MerchantValidationEvent'");
      const methodName = d.methodName === undefined ? '' : str(d.methodName, "Failed to construct 'MerchantValidationEvent'", Infinity);
      if (methodName !== '') validatePMI(methodName);
      const rawURL = d.validationURL === undefined ? '' : str(d.validationURL, "Failed to construct 'MerchantValidationEvent'", Infinity);
      const validationURL = new URLC(rawURL, document.baseURI).href;
      super(type, eventInitDict);
      merchants.set(this, { methodName, validationURL });
    }
    get methodName() { return state(merchants, this).methodName; }
    get validationURL() { return state(merchants, this).validationURL; }
    complete(merchantSessionPromise) {
      state(merchants, this);
      if (arguments.length < 1) throw new TypeErrorC("Failed to execute 'complete' on 'MerchantValidationEvent': 1 argument required, but only 0 present.");
      if (!this.isTrusted || this.eventPhase === 0) {
        throw dom('complete() needs an event the user agent is dispatching.', 'InvalidStateError');
      }
      throw dom('The event does not belong to a payment request being validated.', 'InvalidStateError');
    }
  }

  // ---- event handler attributes --------------------------------------------------------------------
  function handler(proto, type, owners) {
    const handlers = new WeakMap();
    const name = 'on' + type, g = 'get ' + name, st = 'set ' + name;
    const getFn = { [g]() { state(owners, this); return handlers.get(this)?.value ?? null; } }[g];
    const setFn = {
      [st](v) {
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
      },
    }[st];
    define(proto, name, { enumerable: true, configurable: true, get: getFn, set: setFn });
  }
  handler(PaymentRequest.prototype, 'shippingaddresschange', requests);
  handler(PaymentRequest.prototype, 'shippingoptionchange', requests);
  handler(PaymentRequest.prototype, 'paymentmethodchange', requests);
  handler(PaymentRequest.prototype, 'merchantvalidation', requests);
  handler(PaymentResponse.prototype, 'payerdetailchange', responses);

  for (const C of [PaymentRequest, PaymentResponse, PaymentRequestUpdateEvent, PaymentMethodChangeEvent, MerchantValidationEvent]) {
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
  define(MerchantValidationEvent, 'length', { value: 1, configurable: true });
  define(MerchantValidationEvent.prototype.complete, 'length', { value: 1, configurable: true });
  define(PaymentResponse, 'length', { value: 0, configurable: true });
  define(PaymentResponse.prototype.retry, 'length', { value: 0, configurable: true });
  define(PaymentResponse.prototype.complete, 'length', { value: 0, configurable: true });

  return { PaymentRequest, PaymentResponse, PaymentRequestUpdateEvent, PaymentMethodChangeEvent, MerchantValidationEvent };
});
