// Local Font Access for one realm (https://wicg.github.io/local-font-access/): `queryLocalFonts()`
// and `FontData`. The list of installed faces and their sfnt data are the process's fonts
// (font_access.rs `native.faces()` / `native.sfnt(index)`); `native.check()` answers the document-level
// gates: "inactive" (not fully active), "policy" (Permissions Policy `local-fonts`), "granted", or
// "empty" (denied, or asked of a user who is not there: headless Chrome's prompt is dismissed and the
// result is an empty list).
(function (native) {
  'use strict';
  const token = Symbol('pyro');
  const O = Object;
  const PromiseC = Promise;
  const DOMExceptionC = DOMException;
  const TypeErrorC = TypeError;
  const ArrayC = Array;
  const JSONC = JSON;
  const SetC = Set;
  const reject = (e) => PromiseC.reject(e);
  const isObj = (v) => v !== null && (typeof v === 'object' || typeof v === 'function');
  const illegal = () => new TypeErrorC("Failed to construct 'FontData': Illegal constructor");
  const invocation = (what) => new TypeErrorC(`Failed to execute '${what}' on 'FontData': Illegal invocation`);

  // The installed faces, [postscriptName, fullName, family, style] each, sorted by PostScript name:
  // the same for the life of the process, so read once per realm.
  let faces = null;
  const allFaces = () => (faces ??= JSONC.parse(native.faces()));

  const data = new WeakMap();
  class FontData {
    constructor(t, index, names) {
      if (t !== token) throw illegal();
      data.set(this, { index, names });
    }
    get postscriptName() {
      const d = data.get(this);
      if (!d) throw invocation('postscriptName');
      return d.names[0];
    }
    get fullName() {
      const d = data.get(this);
      if (!d) throw invocation('fullName');
      return d.names[1];
    }
    get family() {
      const d = data.get(this);
      if (!d) throw invocation('family');
      return d.names[2];
    }
    get style() {
      const d = data.get(this);
      if (!d) throw invocation('style');
      return d.names[3];
    }
    blob() {
      const d = data.get(this);
      if (!d) return reject(invocation('blob'));
      try {
        return PromiseC.resolve(native.sfnt(d.index));
      } catch (e) {
        return reject(new DOMExceptionC('The font data could not be read.', 'NotFoundError'));
      }
    }
  }
  for (const k of O.getOwnPropertyNames(FontData.prototype)) {
    if (k === 'constructor') continue;
    const d = O.getOwnPropertyDescriptor(FontData.prototype, k);
    d.enumerable = true;
    O.defineProperty(FontData.prototype, k, d);
  }
  O.defineProperty(FontData.prototype, Symbol.toStringTag, { value: 'FontData', configurable: true });

  // QueryOptions: `postscriptNames`, a sequence<DOMString> (absent: every face).
  const wanted = (options) => {
    if (options !== undefined && options !== null && !isObj(options)) {
      throw new TypeErrorC("Failed to execute 'queryLocalFonts' on 'Window': The provided value is not of type 'QueryOptions'.");
    }
    const list = options === undefined || options === null ? undefined : options.postscriptNames;
    if (list === undefined) return null;
    if (!isObj(list) || typeof list[Symbol.iterator] !== 'function') {
      throw new TypeErrorC("Failed to execute 'queryLocalFonts' on 'Window': Failed to read the 'postscriptNames' property from 'QueryOptions': The provided value cannot be converted to a sequence.");
    }
    return new SetC(ArrayC.from(list, (name) => String(name)));
  };

  // `[SecureContext] Promise<sequence<FontData>> queryLocalFonts(optional QueryOptions options = {})`:
  // length 0.
  const queryLocalFonts = {
    queryLocalFonts() {
      try {
        const names = wanted(arguments[0]);
        switch (native.check()) {
          case 'inactive':
            throw new DOMExceptionC("Failed to execute 'queryLocalFonts' on 'Window': The execution context is not valid.", 'InvalidStateError');
          case 'policy':
            throw new DOMExceptionC("Failed to execute 'queryLocalFonts' on 'Window': Permissions policy blocks access to Local Fonts.", 'SecurityError');
          case 'empty':
            return PromiseC.resolve([]);
        }
        const result = [];
        const all = allFaces();
        for (let i = 0; i < all.length; i++) {
          if (names === null || names.has(all[i][0])) result.push(new FontData(token, i, all[i]));
        }
        return PromiseC.resolve(result);
      } catch (e) {
        return reject(e);
      }
    },
  }.queryLocalFonts;
  return { FontData, queryLocalFonts };
});
