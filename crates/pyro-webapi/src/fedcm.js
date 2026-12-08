// Federated Credential Management (https://w3c-fedid.github.io/FedCM/): the IDL surface for one realm.
// `navigator.credentials.get({identity})` (called by credentials.js with the `make` that builds its
// IdentityCredential), IdentityCredential.disconnect(), IdentityProvider.getUserInfo() / close() / resolve(),
// navigator.login.setStatus(), IdentityCredentialError.
//
// This is all it is. The page's script can patch every built-in this file uses, so nothing here may be trusted
// with a decision or a secret: the requests to the identity provider, their responses, the login status, the
// approved accounts, the policy and CSP checks, the dialog, the auto re-authentication and the rejection delay
// are all native (fedcm.rs, fedcm_flow.rs). This file converts the arguments (WebIDL: the order in which members
// are read, the exceptions it throws), gives the natives a plain request, and turns what its one callback tells it
// into the promise's value or the exception. The only IdP data that reaches it are what the specification hands
// to the page: the token, the error's `code` and `url`, the user info of getUserInfo().
//   native.get(requestJson, mediation, cb) -> handle     cb(kind, ...): 0 value..., 1 DOMException (name, message),
//                                                       2 IdentityCredentialError (message, error, url), 3 aborted
//   native.abort(handle); native.disconnect(optionsJson, cb); native.userInfo(optionsJson, cb)
//   native.setStatus(loggedIn); native.resolveContinuation(kind, tokenJson, accountId) -> whether it was the
//   window a request waits for; native.topLevel()
(function (native) {
  'use strict';
  const token = Symbol('pyro');
  const O = Object;
  const PromiseC = Promise;
  const DOMExceptionC = DOMException;
  const TypeErrorC = TypeError;
  const JSONC = JSON;
  const ArrayC = Array;
  const WeakMapC = WeakMap;
  const SymbolIterator = Symbol.iterator;
  const apply = Reflect.apply;
  const resolve = (v) => PromiseC.resolve(v);
  const reject = (e) => PromiseC.reject(e);
  const dom = (message, name) => new DOMExceptionC(message, name);
  const typeError = (message) => new TypeErrorC(message);
  const illegal = (name) => typeError(`Failed to construct '${name}': Illegal constructor`);
  const invocation = () => typeError('Illegal invocation');
  const isObj = (v) => v !== null && (typeof v === 'object' || typeof v === 'function');
  const tag = (C, name) => O.defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });

  // ---- WebIDL conversions

  const usv = (v) => { const s = `${v}`; return typeof s.toWellFormed === 'function' ? s.toWellFormed() : s; };
  const required = (v, what) => { if (v === undefined) throw typeError(`${what} is required`); return v; };
  const sequence = (v, what) => {
    if (!isObj(v) || typeof v[SymbolIterator] !== 'function') throw typeError(`${what} is not a sequence`);
    const out = [];
    for (const item of v) out[out.length] = item;
    return out;
  };
  const enumOf = (v, values, what) => {
    const s = `${v}`;
    if (!values.includes(s)) throw typeError(`The provided value '${s}' is not a valid enum value of ${what}`);
    return s;
  };
  // A dictionary argument: `undefined` and null are the empty one, anything else must be an object.
  const dict = (v, what) => {
    if (v === undefined || v === null) return {};
    if (!isObj(v)) throw typeError(`${what} is not an object`);
    return v;
  };

  const signalReason = O.getOwnPropertyDescriptor(AbortSignal.prototype, 'reason').get;
  const addListener = EventTarget.prototype.addEventListener;
  const removeListener = EventTarget.prototype.removeEventListener;

  // ---- IdentityCredentialError

  const errorSlots = new WeakMapC();
  class IdentityCredentialError extends DOMExceptionC {
    // IdentityCredentialErrorInit: `error` and `url` (a `code` member is not part of the interface).
    constructor(message = '', init = {}) {
      super(`${message}`, 'IdentityCredentialError');
      const d = dict(init, 'IdentityCredentialErrorInit');
      errorSlots.set(this, { error: d.error === undefined ? '' : `${d.error}`, url: d.url === undefined ? '' : usv(d.url) });
    }
    get error() { const s = errorSlots.get(this); if (s === undefined) throw invocation(); return s.error; }
    get url() { const s = errorSlots.get(this); if (s === undefined) throw invocation(); return s.url; }
  }
  tag(IdentityCredentialError, 'IdentityCredentialError');

  // ---- the request options

  // IdentityProviderRequestOptions; the members are read in the lexicographic order of WebIDL, so a getter that
  // throws (a `params` member) passes its exception through. The result is a plain object of strings: the native
  // side checks it again (everything in it is the page's own choice anyway).
  const readProvider = (v) => {
    const d = dict(v, 'provider');
    const p = {};
    p.clientId = usv(required(d.clientId, 'clientId'));
    p.configURL = usv(required(d.configURL, 'configURL'));
    if (d.domainHint !== undefined) p.domainHint = usv(d.domainHint);
    if (d.fields !== undefined) p.fields = sequence(d.fields, 'fields').map((f) => `${f}`);
    if (d.loginHint !== undefined) p.loginHint = usv(d.loginHint);
    if (d.nonce !== undefined) p.nonce = usv(d.nonce);
    if (d.params !== undefined) {
      // The IdP's own parameters: the own enumerable string keys, each value read once (a getter's exception passes
      // through), sent as JSON, so a value keeps its type (number, object, array).
      if (!isObj(d.params)) throw typeError('params is not an object');
      const params = {};
      for (const key of O.keys(d.params)) params[usv(key)] = d.params[key];
      p.params = JSONC.stringify(params);
    }
    return p;
  };
  const readIdentity = (identity) => {
    if (!isObj(identity)) throw typeError("The provided value is not of type 'IdentityCredentialRequestOptions'");
    const providers = sequence(required(identity.providers, 'providers'), 'providers').map(readProvider);
    const mode = identity.mode === undefined ? 'passive' : enumOf(identity.mode, ['active', 'passive'], 'IdentityCredentialRequestMode');
    const context = identity.context === undefined ? 'signin' : enumOf(identity.context, ['signin', 'signup', 'use', 'continue'], 'IdentityCredentialRequestOptionsContext');
    return { providers, mode, context };
  };

  // What the native callback tells: the value (`make` builds it), or the error to reject with.
  const settle = (finish, res, rej, make, signal) => (kind, a, b, c) => {
    if (kind === 0) finish(res, make === undefined ? a : make(a, b, c));
    else if (kind === 1) finish(rej, dom(b, a));
    else if (kind === 2) finish(rej, new IdentityCredentialError(a, { error: b, url: c }));
    else if (signal !== undefined) finish(rej, apply(signalReason, signal, []));
  };

  const get = (identity, mediation, signal, make) => {
    const req = readIdentity(identity);
    return new PromiseC((res, rej) => {
      let handle;
      let ended = false;
      const finish = (fn, v) => {
        if (ended) return;
        ended = true;
        if (signal !== undefined) apply(removeListener, signal, ['abort', onAbort]);
        fn(v);
      };
      // The native side ends the request as aborted (callback kind 3), unless it had already ended in another way
      // (that outcome is then the one the page gets, as when a request fails before the abort).
      const onAbort = () => { if (!ended) native.abort(handle); };
      if (signal !== undefined) apply(addListener, signal, ['abort', onAbort]);
      try {
        handle = native.get(JSONC.stringify(req), mediation, settle(finish, res, rej, make, signal));
      } catch (e) {
        finish(rej, e);
      }
    });
  };

  // ---- IdentityCredential.disconnect()

  const disconnect = (options) => {
    const d = dict(options, 'IdentityCredentialDisconnectOptions');
    const configURL = usv(required(d.configURL, 'configURL'));
    const clientId = usv(required(d.clientId, 'clientId'));
    const accountHint = usv(required(d.accountHint, 'accountHint'));
    return new PromiseC((res, rej) => {
      let ended = false;
      const finish = (fn, v) => { if (!ended) { ended = true; fn(v); } };
      try {
        native.disconnect(JSONC.stringify({ configURL, clientId, accountHint }), settle(finish, res, rej));
      } catch (e) {
        finish(rej, e);
      }
    });
  };

  // ---- IdentityProvider

  class IdentityProvider {
    constructor(...args) { if (args[0] !== token) throw illegal('IdentityProvider'); }
    static getUserInfo(config) {
      try {
        if (arguments.length < 1) throw typeError("Failed to execute 'getUserInfo' on 'IdentityProvider': 1 argument required, but only 0 present.");
        const d = dict(config, 'IdentityProviderConfig');
        const clientId = usv(required(d.clientId, 'clientId'));
        const configURL = usv(required(d.configURL, 'configURL'));
        return new PromiseC((res, rej) => {
          let ended = false;
          const finish = (fn, v) => { if (!ended) { ended = true; fn(v); } };
          try {
            native.userInfo(JSONC.stringify({ configURL, clientId }), settle(finish, res, rej));
          } catch (e) {
            finish(rej, e);
          }
        });
      } catch (e) {
        return reject(e);
      }
    }
    // The window of a FedCM request (its login window, or the one `continue_on` named) ends with close() (the user
    // logged in) or resolve() (the IdP's token); in any other document these throw.
    static close() {
      if (!native.topLevel() || !native.resolveContinuation('close', 'null')) {
        throw dom('This document was not opened by a FedCM request.', 'InvalidStateError');
      }
    }
    static resolve(tokenValue, options) {
      try {
        if (arguments.length < 1) throw typeError("Failed to execute 'resolve' on 'IdentityProvider': 1 argument required, but only 0 present.");
        const d = dict(options, 'IdentityProviderResolveOptions');
        if (d.redirect) throw dom('Redirects are not supported.', 'NotSupportedError');
        const accountId = d.accountId === undefined ? undefined : usv(d.accountId);
        const text = JSONC.stringify(tokenValue);
        if (text === undefined) throw typeError('The token is not JSON.');
        if (!native.topLevel() || !native.resolveContinuation('resolve', text, accountId)) {
          throw dom('This document was not opened by a FedCM request.', 'InvalidStateError');
        }
        return resolve(undefined);
      } catch (e) {
        return reject(e);
      }
    }
  }
  tag(IdentityProvider, 'IdentityProvider');

  // ---- navigator.login

  class NavigatorLogin {
    constructor(...args) { if (args[0] !== token) throw illegal('NavigatorLogin'); }
    setStatus(status, options) {
      try {
        if (!(this instanceof NavigatorLogin)) throw invocation();
        if (arguments.length < 1) throw typeError("Failed to execute 'setStatus' on 'NavigatorLogin': 1 argument required, but only 0 present.");
        const s = enumOf(status, ['logged-in', 'logged-out'], 'LoginStatus');
        let pushedAccounts = null;
        if (options !== undefined && options !== null) {
          const opts = dict(options, 'LoginStatusOptions');
          if (opts.accounts !== undefined) {
            pushedAccounts = [];
            for (const acc of sequence(opts.accounts, 'accounts')) {
              const a = dict(acc, 'IdentityProviderAccount');
              pushedAccounts[pushedAccounts.length] = {
                id: usv(required(a.id, 'id')),
                name: usv(required(a.name, 'name')),
                email: usv(required(a.email, 'email')),
                picture: a.picture !== undefined ? usv(a.picture) : '',
                given_name: a.given_name !== undefined ? usv(a.given_name) : '',
              };
            }
          }
        }
        native.setStatus(s === 'logged-in', pushedAccounts === null ? null : JSONC.stringify(pushedAccounts));
        return resolve(undefined);
      } catch (e) {
        return reject(e);
      }
    }
  }
  tag(NavigatorLogin, 'NavigatorLogin');

  for (const C of [IdentityProvider, NavigatorLogin, IdentityCredentialError]) {
    for (const target of [C.prototype, C]) {
      for (const k of O.getOwnPropertyNames(target)) {
        if (k === 'constructor' || k === 'prototype' || k === 'length' || k === 'name') continue;
        const d = O.getOwnPropertyDescriptor(target, k);
        d.enumerable = true;
        O.defineProperty(target, k, d);
      }
    }
  }

  return { IdentityProvider, IdentityCredentialError, NavigatorLogin, login: new NavigatorLogin(token), get, disconnect };
});
