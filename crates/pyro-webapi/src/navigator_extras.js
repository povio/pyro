// navigator.userAgentData, navigator.permissions, navigator.clipboard,
// ClipboardItem and Notification for one realm, made on first use. `native` reads the page's
// client hints, its context's permission table and clipboard:
//   uaLow() -> {brands, mobile, platform} (the low-entropy client hints)
//   uaHigh(names) -> the requested high-entropy hints the permissions policy lets this document see ({} when none)
//   permissionState(name) -> 'granted' | 'denied' | 'prompt'
//   watchPermissions(refresh): refresh() runs in a task after a permission
//     change (once per realm, from the first status with a change listener)
//   clipboardRead() -> JSON [[type, data, binary]] or null (not granted)
//   clipboardWritable() -> false when writing is denied
//   clipboardWrite(json) stores [[type, data, binary]]
//   geolocationPosition() -> the override's coordinates, or null
// Binary data travels as a string of byte-valued characters. Shapes, order
// and messages follow Chrome 156.
(function (native) {
  'use strict';
  const token = Symbol('pyro');
  const O = Object;
  const freeze = O.freeze;
  const defineProperty = O.defineProperty;
  const parse = JSON.parse;  // (clipboard contents only: client hints never pass through JSON in script)
  const stringify = JSON.stringify;
  const PromiseC = Promise;
  const DateC = Date;
  const resolved = (v) => PromiseC.resolve(v);
  const rejected = (e) => PromiseC.reject(e);
  const DOMExceptionC = DOMException;
  const BlobC = Blob;
  const EventTargetC = EventTarget;
  const EventC = Event;
  const TypeErrorC = TypeError;
  const fromCharCode = String.fromCharCode;
  const illegal = (name) => new TypeErrorC(`Failed to construct '${name}': Illegal constructor`);
  const tag = (C, name) => defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
  // Host EventTarget instances answer Symbol.toStringTag themselves; own
  // tags keep subclasses reporting their own name.
  const ownTag = (o, name) => defineProperty(o, Symbol.toStringTag, { value: name, configurable: true });
  const iterable = (v) => v !== null && typeof v === 'object' && typeof v[Symbol.iterator] === 'function';

  // Chrome returns fresh brand objects each time: a frozen array from
  // `brands`, a plain one from getHighEntropyValues.
  const brandList = (list) => list.map((b) => ({ brand: b.brand, version: b.version }));

  const uaDataSet = new WeakSet();
  class NavigatorUAData {
    constructor(...args) {
      if (args[0] !== token) throw illegal('NavigatorUAData');
      uaDataSet.add(this);
    }
    get brands() {
      if (!uaDataSet.has(this)) throw illegalOp('brands', 'NavigatorUAData');
      return freeze(brandList(native.uaLow().brands));
    }
    get mobile() {
      if (!uaDataSet.has(this)) throw illegalOp('mobile', 'NavigatorUAData');
      return native.uaLow().mobile;
    }
    get platform() {
      if (!uaDataSet.has(this)) throw illegalOp('platform', 'NavigatorUAData');
      return native.uaLow().platform;
    }
    getHighEntropyValues(hints) {
      if (!uaDataSet.has(this)) return rejected(illegalOp('getHighEntropyValues', 'NavigatorUAData'));
      if (arguments.length === 0) {
        return rejected(new TypeErrorC("Failed to execute 'getHighEntropyValues' on 'NavigatorUAData': 1 argument required, but only 0 present."));
      }
      if (!iterable(hints)) {
        return rejected(new TypeErrorC("Failed to execute 'getHighEntropyValues' on 'NavigatorUAData': The provided value cannot be converted to a sequence."));
      }
      const data = native.uaLow();
      const values = { brands: this.brands, mobile: data.mobile, platform: data.platform };
      // UA Client Hints: the `ch-ua-high-entropy-values` policy-controlled feature gates everything but the
      // low-entropy values. The hints are converted first (their conversion errors surface in order), then the
      // native answers only the requested ones, and only if the policy allows: this script never held the rest.
      const names = [];
      for (const hint of hints) names[names.length] = String(hint);
      const high = native.uaHigh(names);
      for (const key of O.keys(high)) values[key] = high[key];
      // Chrome reports the keys in sorted order.
      const out = {};
      for (const key of O.keys(values).sort()) out[key] = values[key];
      // UA-CH: resolve getHighEntropyValues in a queued task (not a microtask).
      return new PromiseC((resolve) => {
        if (typeof setTimeout === 'function') setTimeout(() => resolve(out), 0);
        else resolve(out);
      });
    }
    toJSON() {
      if (!uaDataSet.has(this)) throw illegalOp('toJSON', 'NavigatorUAData');
      return { brands: this.brands, mobile: this.mobile, platform: this.platform };
    }
  }
  tag(NavigatorUAData, 'NavigatorUAData');

  const NAMES = new Set([
    'accelerometer', 'ambient-light-sensor', 'background-fetch', 'background-sync', 'bluetooth', 'camera', 'captured-surface-control',
    'clipboard-read', 'clipboard-write', 'display-capture', 'fullscreen', 'geolocation', 'gyroscope', 'idle-detection',
    'keyboard-lock', 'local-fonts', 'magnetometer', 'microphone', 'midi', 'nfc', 'notifications',
    'payment-handler', 'periodic-background-sync', 'persistent-storage', 'pointer-lock', 'push',
    'screen-wake-lock', 'speaker-selection', 'storage-access', 'system-wake-lock',
    'top-level-storage-access', 'window-management', 'xr-spatial-tracking',
  ]);

  const statusData = new WeakMap();
  // Statuses with change listeners stay alive (and are re-read after each
  // permission change) even when the page keeps no reference to them.
  const watched = new Set();
  let watching = false;
  const refresh = () => {
    for (const status of watched) {
      const d = statusData.get(status);
      const state = native.permissionState(d.name);
      if (state !== d.state) {
        d.state = state;
        status.dispatchEvent(new EventC('change'));
      }
    }
  };
  const watch = (status) => {
    watched.add(status);
    if (!watching) {
      watching = true;
      native.watchPermissions(refresh);
    }
  };
  const addListener = EventTargetC.prototype.addEventListener;
  class PermissionStatus extends EventTargetC {
    constructor(t, name) {
      if (t !== token) throw illegal('PermissionStatus');
      super();
      ownTag(this, 'PermissionStatus');
      const d = { name, onchange: null, state: native.permissionState(name), handler: false };
      statusData.set(this, d);
      defineProperty(this, 'addEventListener', {
        value: function addEventListener(type, ...rest) {
          if (String(type) === 'change') watch(this);
          return addListener.call(this, type, ...rest);
        },
        writable: true,
        configurable: true,
      });
    }
    get name() {
      return statusData.get(this).name;
    }
    get state() {
      return native.permissionState(statusData.get(this).name);
    }
    get onchange() {
      return statusData.get(this).onchange;
    }
    set onchange(v) {
      const d = statusData.get(this);
      d.onchange = typeof v === 'function' || (v !== null && typeof v === 'object') ? v : null;
      if (d.onchange !== null && !d.handler) {
        d.handler = true;
        watch(this);
        addListener.call(this, 'change', (e) => {
          if (typeof d.onchange === 'function') d.onchange.call(this, e);
        });
      }
    }
  }
  tag(PermissionStatus, 'PermissionStatus');

  const permissionsError = (op, rest) => new TypeErrorC(`Failed to execute '${op}' on 'Permissions': ${rest}`);
  const permissionsQuery = (op, argc, descriptor) => {
    // Permissions "query": a document that is not fully active rejects InvalidStateError (in this realm's
    // DOMException) before the descriptor is looked at.
    if (!native.active()) return rejected(new DOMExceptionC(`Failed to execute '${op}' on 'Permissions': The document is not fully active.`, 'InvalidStateError'));
    if (argc === 0) return rejected(permissionsError(op, '1 argument required, but only 0 present.'));
    if (descriptor === null || typeof descriptor !== 'object') {
      return rejected(permissionsError(op, 'parameter 1 is not of type \'object\'.'));
    }
    const name = descriptor.name;
    if (name === undefined) {
      return rejected(permissionsError(op, "Failed to read the 'name' property from 'PermissionDescriptor': Required member is undefined."));
    }
    if (!NAMES.has(String(name))) {
      return rejected(permissionsError(op, `Failed to read the 'name' property from 'PermissionDescriptor': The provided value '${String(name)}' is not a valid enum value of type PermissionName.`));
    }
    // "query": the descriptor is converted twice, first to PermissionDescriptor and then to the dictionary of its
    // name's descriptor type: a type with members of its own (midi's sysex, push's userVisibleOnly) reads `name`
    // again, which a page observes through a getter (permissions/midi-permission.html).
    let typed = descriptor;
    if (String(name) === 'midi') typed = { name: descriptor.name, sysex: !!descriptor.sysex };
    else if (String(name) === 'push') typed = { name: descriptor.name, userVisibleOnly: !!descriptor.userVisibleOnly };
    else if (String(name) === 'fullscreen') typed = { name: descriptor.name, allowWithoutGesture: !!descriptor.allowWithoutGesture };
    if (String(name) === 'push' && !typed.userVisibleOnly) {
      return rejected(new DOMExceptionC(`Failed to execute '${op}' on 'Permissions': Push Permission without userVisibleOnly:true isn't supported yet.`, 'NotSupportedError'));
    }
    if (String(name) === 'fullscreen' && !typed.allowWithoutGesture) {
      return rejected(permissionsError(op, "Fullscreen Permission without allowWithoutGesture:true isn't supported."));
    }
    return resolved(new PermissionStatus(token, String(name)));
  };
  class Permissions {
    constructor(t) {
      if (t !== token) throw illegal('Permissions');
    }
    query(descriptor) {
      return permissionsQuery('query', arguments.length, descriptor);
    }
    request(permissionDesc) {
      return permissionsQuery('request', arguments.length, permissionDesc);
    }
    revoke(permissionDesc) {
      return permissionsQuery('revoke', arguments.length, permissionDesc);
    }
  }
  tag(Permissions, 'Permissions');

  // Same-origin realms share their ClipboardItems (a native slot, not a per-realm WeakMap).
  const itemData = native.itemSlot;
  const itemError = (rest) => new TypeErrorC(`Failed to construct 'ClipboardItem': ${rest}`);
  const MIME_TOKEN = /^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/;
  const SUPPORTS = new Set(['text/plain', 'text/html', 'image/png', 'text/uri-list', 'image/svg+xml']);
  const isValidMimeEssence = (essence) => {
    const slash = essence.indexOf('/');
    if (slash <= 0 || slash === essence.length - 1 || essence.indexOf('/', slash + 1) !== -1) return false;
    return MIME_TOKEN.test(essence.slice(0, slash)) && MIME_TOKEN.test(essence.slice(slash + 1));
  };
  const parseClipboardMime = (raw, allowParams) => {
    const str = String(raw);
    const isCustom = str.startsWith('web ');
    const rest = isCustom ? str.slice(4) : str;
    const semi = rest.indexOf(';');
    if (semi === -1) return isValidMimeEssence(rest) ? { isCustom, essence: rest } : null;
    if (!allowParams) return null;
    const essence = rest.slice(0, semi);
    return isValidMimeEssence(essence) ? { isCustom, essence } : null;
  };
  class ClipboardItem {
    constructor(items, options = {}) {
      if (arguments.length === 0) throw itemError('1 argument required, but only 0 present.');
      if (items === null || typeof items !== 'object') {
        throw itemError('Only objects can be converted to record<K,V> types');
      }
      if (options !== undefined && options !== null && typeof options !== 'object') {
        throw itemError("The provided value is not of type 'ClipboardItemOptions'.");
      }
      const ps = options == null || options.presentationStyle === undefined ? 'unspecified' : String(options.presentationStyle);
      if (ps !== 'unspecified' && ps !== 'inline' && ps !== 'attachment') {
        throw itemError(`Failed to read the 'presentationStyle' property from 'ClipboardItemOptions': The provided value '${ps}' is not a valid enum value of type PresentationStyle.`);
      }
      const entries = [];
      for (const type of O.keys(items)) {
        if (!parseClipboardMime(type, true)) {
          throw itemError(`Invalid MIME type '${type}'.`);
        }
        entries.push([type, items[type]]);
      }
      if (entries.length === 0) throw itemError('Empty dictionary argument');
      itemData.set(this, { entries, types: freeze(entries.map((e) => e[0])), presentationStyle: ps });
    }
    get presentationStyle() {
      if (!itemData.has(this)) throw illegalOp('presentationStyle', 'ClipboardItem');
      return itemData.get(this).presentationStyle;
    }
    get types() {
      if (!itemData.has(this)) throw illegalOp('types', 'ClipboardItem');
      return itemData.get(this).types;
    }
    getType(type) {
      if (!itemData.has(this)) return rejected(illegalOp('getType', 'ClipboardItem'));
      const data = itemData.get(this);
      // An item read from the clipboard is stale once the clipboard changed, even for a type read before.
      if (data.generation !== undefined && data.generation !== native.clipboardGeneration()) {
        return rejected(new DOMExceptionC("Failed to execute 'getType' on 'ClipboardItem': The clipboard changed since this item was read.", 'InvalidStateError'));
      }
      const typeStr = String(type);
      if (!parseClipboardMime(typeStr, true)) {
        return rejected(new TypeErrorC(`Failed to execute 'getType' on 'ClipboardItem': Invalid MIME type '${typeStr}'.`));
      }
      const entry = data.entries.find((e) => e[0] === typeStr);
      if (!entry) {
        return rejected(new DOMExceptionC("Failed to execute 'getType' on 'ClipboardItem': The type was not found", 'NotFoundError'));
      }
      return resolved(entry[1]).then((v) => (v instanceof BlobC ? v : new BlobC([String(v)], { type: entry[0] })));
    }
    static supports(type) {
      const parsed = parseClipboardMime(type, false);
      return parsed !== null && (parsed.isCustom || SUPPORTS.has(parsed.essence));
    }
  }
  defineProperty(ClipboardItem, 'supports', { value: ClipboardItem.supports, enumerable: true, writable: true, configurable: true });
  tag(ClipboardItem, 'ClipboardItem');

  const changeEventData = new WeakMap();
  class ClipboardChangeEvent extends EventC {
    constructor(type, init = {}) {
      if (arguments.length === 0) {
        throw new TypeErrorC("Failed to construct 'ClipboardChangeEvent': 1 argument required, but only 0 present.");
      }
      if (init !== undefined && init !== null && typeof init !== 'object') {
        throw new TypeErrorC("Failed to construct 'ClipboardChangeEvent': The provided value is not of type 'ClipboardChangeEventInit'.");
      }
      super(type, init ?? undefined);
      const typesRaw = init && init.types !== undefined ? Array.from(init.types, String) : [];
      const rawId = init && init.changeId !== undefined ? init.changeId : 0n;
      let changeId;
      if (typeof rawId === 'bigint') changeId = rawId;
      else if (typeof rawId === 'number' || typeof rawId === 'string' || typeof rawId === 'boolean') changeId = BigInt(rawId);
      else changeId = BigInt(String(rawId));
      changeEventData.set(this, { types: freeze(typesRaw), changeId });
    }
    get types() {
      if (!changeEventData.has(this)) throw illegalOp('types', 'ClipboardChangeEvent');
      return changeEventData.get(this).types;
    }
    get changeId() {
      if (!changeEventData.has(this)) throw illegalOp('changeId', 'ClipboardChangeEvent');
      return changeEventData.get(this).changeId;
    }
  }
  tag(ClipboardChangeEvent, 'ClipboardChangeEvent');

  const bytesToString = (buffer) => {
    const bytes = new Uint8Array(buffer);
    let out = '';
    for (let i = 0; i < bytes.length; i += 8192) out += fromCharCode.apply(null, bytes.subarray(i, i + 8192));
    return out;
  };
  const stringToBytes = (s) => {
    const bytes = new Uint8Array(s.length);
    for (let i = 0; i < s.length; i++) bytes[i] = s.charCodeAt(i);
    return bytes;
  };
  // PNG signature, then an IHDR chunk of 13 bytes.
  const isPng = (buffer) => {
    const b = new Uint8Array(buffer);
    const magic = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, 0x49, 0x48, 0x44, 0x52];
    return b.length >= 33 && magic.every((v, i) => b[i] === v);
  };
  const isText = (type) => type.startsWith('text/') || type === 'image/svg+xml';
  // A refusal the natives made (navigator_extras.rs `clipboardRead`/`clipboardWritable`): the permissions policy of the
  // document (Chrome's message), else the permission.
  const denied = (method, what) => {
    if (!native.policy(what === 'Read' ? 'clipboard-read' : 'clipboard-write')) {
      return new DOMExceptionC('The Clipboard API has been blocked because of a permissions policy applied to the current document. See https://goo.gl/EuHzyv for more details.', 'NotAllowedError');
    }
    return new DOMExceptionC(`Failed to execute '${method}' on 'Clipboard': ${what} permission denied.`, 'NotAllowedError');
  };
  const store = (method, entries, seq) => {
    if (!native.clipboardWritable()) return rejected(denied(method, 'Write'));
    native.clipboardWrite(stringify(entries), seq);
    return undefined;
  };

  const clipboards = new WeakSet();
  class Clipboard extends EventTargetC {
    constructor(t) {
      if (t !== token) throw illegal('Clipboard');
      super();
      ownTag(this, 'Clipboard');
      clipboards.add(this);
    }
    readText() {
      if (!clipboards.has(this)) return rejected(illegalOp('readText', 'Clipboard'));
      if (native.detached()) return resolved(undefined);
      const json = native.clipboardRead();
      if (json === null) return rejected(denied('readText', 'Read'));
      const entry = parse(json).find((e) => e[0] === 'text/plain');
      return resolved(entry ? entry[1] : '');
    }
    writeText(text) {
      if (!clipboards.has(this)) return rejected(illegalOp('writeText', 'Clipboard'));
      if (arguments.length === 0) {
        return rejected(new TypeErrorC("Failed to execute 'writeText' on 'Clipboard': 1 argument required, but only 0 present."));
      }
      text = String(text);
      if (native.detached()) return resolved();
      native.clipboardCancelPending();
      return resolved().then(() => store('writeText', [['text/plain', text, false]]));
    }
    read(options = {}) {
      if (!clipboards.has(this)) return rejected(illegalOp('read', 'Clipboard'));
      // ClipboardUnsanitizedFormats: `unsanitized` is a sequence (null is not one); only text/html
      // may be asked for unsanitized.
      try {
        if (options !== undefined && options !== null && typeof options !== 'object' && typeof options !== 'function') {
          throw new TypeErrorC("Failed to execute 'read' on 'Clipboard': The provided value is not of type 'ClipboardUnsanitizedFormats'.");
        }
        const unsanitized = options == null ? undefined : options.unsanitized;
        if (unsanitized !== undefined) {
          if (unsanitized === null || typeof unsanitized[Symbol.iterator] !== 'function') {
            throw new TypeErrorC("Failed to execute 'read' on 'Clipboard': The provided value cannot be converted to a sequence.");
          }
          for (const format of unsanitized) {
            if (String(format) !== 'text/html') {
              return rejected(new DOMExceptionC(`Failed to execute 'read' on 'Clipboard': Unsanitized ${String(format)} is not supported.`, 'NotAllowedError'));
            }
          }
        }
      } catch (e) {
        return rejected(e);
      }
      if (native.detached()) return resolved(undefined);
      const json = native.clipboardRead();
      if (json === null) return rejected(denied('read', 'Read'));
      const items = {};
      for (const [type, data, binary] of parse(json)) {
        items[type] = new BlobC([binary ? stringToBytes(data) : data], { type });
      }
      if (!O.keys(items).length) return resolved([]);
      const item = new ClipboardItem(items);
      itemData.get(item).generation = native.clipboardGeneration();
      return resolved([item]);
    }
    write(items) {
      if (!clipboards.has(this)) return rejected(illegalOp('write', 'Clipboard'));
      if (arguments.length === 0) {
        return rejected(new TypeErrorC("Failed to execute 'write' on 'Clipboard': 1 argument required, but only 0 present."));
      }
      if (!iterable(items)) {
        return rejected(new TypeErrorC("Failed to execute 'write' on 'Clipboard': The provided value cannot be converted to a sequence."));
      }
      const list = Array.from(items);
      if (list.some((item) => !itemData.has(item))) {
        return rejected(new TypeErrorC("Failed to execute 'write' on 'Clipboard': Failed to convert value to 'ClipboardItem'."));
      }
      if (list.length > 1) {
        return rejected(new DOMExceptionC("Failed to execute 'write' on 'Clipboard': Support for multiple ClipboardItems is not implemented.", 'NotAllowedError'));
      }
      if (native.detached()) return resolved();
      const pending = [];
      let customCount = 0;
      for (const item of list) {
        const data = itemData.get(item);
        for (const [type, raw] of data.entries) {
          if (!ClipboardItem.supports(type)) {
            return rejected(new DOMExceptionC(`Failed to execute 'write' on 'Clipboard': Type ${type} not supported on write.`, 'NotAllowedError'));
          }
          if (type.startsWith('web ') && ++customCount > 100) {
            return rejected(new DOMExceptionC("Failed to execute 'write' on 'Clipboard': Too many custom formats.", 'NotAllowedError'));
          }
          pending.push(resolved(raw).then((v) => {
            if (!(v instanceof BlobC)) {
              if (!isText(type) && !type.startsWith('web ')) {
                throw new TypeErrorC("Failed to execute 'write' on 'Clipboard': Failed to convert value to 'Blob'.");
              }
              v = new BlobC([String(v)], { type });
            } else if (type.startsWith('web ') && v.type !== type && v.type !== type.slice(4)) {
              throw new DOMExceptionC(`Failed to execute 'write' on 'Clipboard': Blob type ${v.type} does not match custom format ${type}.`, 'NotAllowedError');
            }
            return isText(type) || type.startsWith('web text/')
              ? v.text().then((text) => [type, text, false])
              : v.arrayBuffer().then((buffer) => {
                // An image is decoded before it is stored: bytes that are not one are a DataError.
                if (type === 'image/png' && !isPng(buffer)) {
                  throw new DOMExceptionC("Failed to execute 'write' on 'Clipboard': Failed to decode the image/png data.", 'DataError');
                }
                return [type, bytesToString(buffer), true];
              });
          }));
        }
      }
      let rejectPending;
      let resolvePending;
      const out = new PromiseC((resolve, reject) => {
        resolvePending = resolve;
        rejectPending = reject;
      });
      const seq = native.clipboardStartWrite(() => {
        rejectPending(new DOMExceptionC("Failed to execute 'write' on 'Clipboard': Clipboard write was superseded.", 'NotAllowedError'));
      });
      PromiseC.all(pending).then(
        (entries) => {
          if (!native.clipboardIsPending(seq)) {
            rejectPending(new DOMExceptionC("Failed to execute 'write' on 'Clipboard': Clipboard write was superseded.", 'NotAllowedError'));
            return;
          }
          const res = store('write', entries, seq);
          if (res && typeof res.then === 'function') res.then(resolvePending, rejectPending);
          else resolvePending(res);
        },
        (err) => {
          native.clipboardClearPending(seq);
          rejectPending(err);
        },
      );
      return out;
    }
  }
  const clipboardHandlers = new WeakMap();
  defineProperty(Clipboard.prototype, 'onclipboardchange', {
    get() {
      if (!clipboards.has(this)) throw new TypeErrorC('Illegal invocation');
      return clipboardHandlers.get(this) ?? null;
    },
    set(value) {
      if (!clipboards.has(this)) throw new TypeErrorC('Illegal invocation');
      const prev = clipboardHandlers.get(this);
      if (prev) this.removeEventListener('clipboardchange', prev);
      const next = typeof value === 'function' ? value : null;
      if (next) {
        clipboardHandlers.set(this, next);
        this.addEventListener('clipboardchange', next);
      } else {
        clipboardHandlers.delete(this);
      }
    },
    enumerable: true,
    configurable: true,
  });
  tag(Clipboard, 'Clipboard');

  // No location source of its own: without a granted permission the request
  // fails as a declined prompt would, without an override as unavailable.
  // WebIDL attributes are enumerable accessors on the prototype (getter named
  // `get <name>`), read from the instance's slot; a foreign receiver throws.
  const slotOf = (map, self) => {
    const d = map.get(self);
    if (d === undefined) throw new TypeErrorC('Illegal invocation');
    return d;
  };
  const attribute = (C, map, name, read) => {
    const d = O.getOwnPropertyDescriptor({ get [name]() { return read(slotOf(map, this)); } }, name);
    d.enumerable = true;
    defineProperty(C.prototype, name, d);
  };
  const operation = (C, name) => {
    const d = O.getOwnPropertyDescriptor(C.prototype, name);
    d.enumerable = true;
    defineProperty(C.prototype, name, d);
  };
  const coordinateKeys = ['accuracy', 'latitude', 'longitude', 'altitude', 'altitudeAccuracy', 'heading', 'speed'];
  const coordinatesData = new WeakMap();
  class GeolocationCoordinates {
    constructor(t, c) {
      if (t !== token) throw illegal('GeolocationCoordinates');
      coordinatesData.set(this, c);
    }
    // [Default] toJSON: the attributes as a plain object.
    toJSON() {
      const c = slotOf(coordinatesData, this);
      const out = {};
      for (const k of coordinateKeys) out[k] = c[k];
      return out;
    }
  }
  for (const k of coordinateKeys) attribute(GeolocationCoordinates, coordinatesData, k, (c) => c[k]);
  operation(GeolocationCoordinates, 'toJSON');
  tag(GeolocationCoordinates, 'GeolocationCoordinates');
  const positionData = new WeakMap();
  class GeolocationPosition {
    constructor(t, coords) {
      if (t !== token) throw illegal('GeolocationPosition');
      positionData.set(this, { coords, timestamp: DateC.now() });
    }
    toJSON() {
      const p = slotOf(positionData, this);
      return { coords: p.coords.toJSON(), timestamp: p.timestamp };
    }
  }
  attribute(GeolocationPosition, positionData, 'coords', (p) => p.coords);
  attribute(GeolocationPosition, positionData, 'timestamp', (p) => p.timestamp);
  operation(GeolocationPosition, 'toJSON');
  tag(GeolocationPosition, 'GeolocationPosition');
  const errorData = new WeakMap();
  class GeolocationPositionError {
    constructor(t, code, message) {
      if (t !== token) throw illegal('GeolocationPositionError');
      errorData.set(this, { code, message });
    }
  }
  attribute(GeolocationPositionError, errorData, 'code', (e) => e.code);
  attribute(GeolocationPositionError, errorData, 'message', (e) => e.message);
  for (const [i, name] of ['PERMISSION_DENIED', 'POSITION_UNAVAILABLE', 'TIMEOUT'].entries()) {
    defineProperty(GeolocationPositionError, name, { value: i + 1, enumerable: true });
    defineProperty(GeolocationPositionError.prototype, name, { value: i + 1, enumerable: true });
  }
  tag(GeolocationPositionError, 'GeolocationPositionError');
  // WebIDL `[Clamp] unsigned long`: NaN is 0, the value is clamped to
  // 0..2^32-1 and rounded to the nearest integer, ties to even.
  const clampUnsignedLong = (value) => {
    const x = Number(value);
    if (x !== x || x <= 0) return 0;
    if (x >= 4294967295) return 4294967295;
    const r = Math.round(x);
    return x % 1 === 0.5 && r % 2 === 1 ? r - 1 : r;
  };
  class Geolocation {
    #next = 1;
    #watches = new Set();
    constructor(t) {
      if (t !== token) throw illegal('Geolocation');
    }
    // Arguments are converted as WebIDL does, in order, before anything is
    // reported: a bad one throws a TypeError from the call itself.
    #request(method, count, success, error, options, stillWanted) {
      const where = `Failed to execute '${method}' on 'Geolocation'`;
      if (count === 0) throw new TypeErrorC(`${where}: 1 argument required, but only 0 present.`);
      if (typeof success !== 'function') throw new TypeErrorC(`${where}: parameter 1 is not of type 'Function'.`);
      if (error !== undefined && error !== null && typeof error !== 'function') {
        throw new TypeErrorC(`${where}: parameter 2 is not of type 'Function'.`);
      }
      if (options !== undefined && options !== null && typeof options !== 'object' && typeof options !== 'function') {
        throw new TypeErrorC(`${where}: parameter 3 ('options') is not an object.`);
      }
      // PositionOptions members are read in lexicographic order; only `accuracyMode` and `timeout`
      // change the outcome here (enableHighAccuracy and maximumAge: there is one source and no cache).
      let accuracyMode = 'precise';
      let timeout = 4294967295;
      if (options !== undefined && options !== null) {
        if (options.accuracyMode !== undefined) {
          const mode = `${options.accuracyMode}`;
          if (mode !== 'precise' && mode !== 'approximate') {
            throw new TypeErrorC(`${where}: Failed to read the 'accuracyMode' property from 'PositionOptions': The provided value '${mode}' is not a valid enum value of type GeolocationAccuracyMode.`);
          }
          accuracyMode = mode;
        }
        void options.enableHighAccuracy;
        void options.maximumAge;
        const limit = options.timeout;
        if (limit !== undefined) timeout = clampUnsignedLong(limit);
      }
      // Permissions Policy `geolocation`: asked (and a refusal reported) in the call, where the caller is on the stack.
      const policyAllows = native.policy('geolocation');
      const isDetached = native.detached();
      resolved().then(() => native.whenActivated(() => {
        if (!stillWanted()) return;
        const fail = (code, message) => {
          if (typeof error === 'function') error(new GeolocationPositionError(token, code, message));
        };
        if (isDetached) return fail(2, 'Document is not fully active');
        if (!policyAllows) return fail(1, 'Geolocation has been disabled in this document by permissions policy.');
        if (native.permissionState('geolocation') !== 'granted') return fail(1, 'User denied Geolocation');
        // Request a position (Geolocation API): a timeout of 0 has run out before any position can be
        // acquired, and nothing is cached to satisfy it.
        if (timeout === 0) return fail(3, 'Timeout expired');
        const position = native.geolocationPosition();
        if (position === null) return fail(2, 'Position update is unavailable');
        if (accuracyMode === 'approximate') {
          position.altitude = null;
          position.altitudeAccuracy = null;
          position.heading = null;
          position.speed = null;
        }
        success(new GeolocationPosition(token, new GeolocationCoordinates(token, position)));
      }));
      return !isDetached;
    }
    getCurrentPosition(success, error = undefined, options = undefined) {
      this.#request('getCurrentPosition', arguments.length, success, error, options, () => true);
    }
    // One report per watch: an override changing later does not call back.
    watchPosition(success, error = undefined, options = undefined) {
      const watches = this.#watches;
      const id = this.#next;
      const active = this.#request('watchPosition', arguments.length, success, error, options, () => !active || watches.has(id));
      if (!active) return 0;
      // The id is taken only once the arguments were accepted and the document is fully active.
      this.#next++;
      watches.add(id);
      return id;
    }
    clearWatch(id) {
      if (arguments.length === 0) {
        throw new TypeErrorC("Failed to execute 'clearWatch' on 'Geolocation': 1 argument required, but only 0 present.");
      }
      this.#watches.delete(id | 0);
    }
  }
  operation(Geolocation, 'getCurrentPosition');
  operation(Geolocation, 'watchPosition');
  operation(Geolocation, 'clearWatch');
  tag(Geolocation, 'Geolocation');
  // None of the four has a constructor (WebIDL: the interface object's length is 0, the token argument is ours).
  for (const C of [Geolocation, GeolocationPosition, GeolocationCoordinates, GeolocationPositionError]) {
    defineProperty(C, 'length', { value: 0, configurable: true });
  }

  // Notification (non-persistent). Nothing is displayed: a notification of
  // a document whose 'notifications' permission is granted reports 'show'
  // as Chrome's headless platform does, any other one 'error'. permission
  // reads the context's table ('prompt' is 'default'); requestPermission
  // has no user to ask, so it reports that state.
  const notificationPermission = () => {
    // Notifications API "permission state": a non-secure context never has the permission
    // ('denied', as Chrome reports; the Notification interface itself stays exposed).
    if (!native.secure()) return 'denied';
    if (!native.worker && native.prerendering()) return 'default';
    const state = native.permissionState('notifications');
    return state === 'prompt' ? 'default' : state;
  };
  const notificationData = new WeakMap();
  const notificationsByTag = new Map();
  const notificationError = (rest) => new TypeErrorC(`Failed to construct 'Notification': ${rest}`);
  const DIRECTIONS = ['auto', 'ltr', 'rtl'];
  // A realm without timers still gets the rest of this module.
  const setTimeoutC = globalThis.setTimeout;
  const apply = Reflect.apply, iteratorKey = Symbol.iterator;
  // A task of a window whose document is gone (a closed popup's Notification) is never run; queueing it
  // is not an error (the realm's setTimeout throws there).
  const queueTask = (f) => {
    try { apply(setTimeoutC, globalThis, [f, 0]); } catch (e) { /* the document is no longer fully active */ }
  };
  const stringMember = (value) => value === undefined ? '' : `${value}`;
  const urlMember = (value) => {
    if (value === undefined) return '';
    try {
      return new URL(value, native.worker ? globalThis.location.href : document.baseURI).href;
    } catch (e) {
      return '';
    }
  };
  const optionalString = value => value === undefined ? undefined : `${value}`;
  const notificationObject = v => v !== null && (typeof v === 'object' || typeof v === 'function');
  // WebIDL sequence conversion propagates a member conversion error directly.
  const readActions = value => {
    if (value === undefined) return [];
    if (!notificationObject(value)) throw notificationError('NotificationOptions.actions must be a sequence.');
    const iterator = apply(value[iteratorKey], value, []);
    if (!notificationObject(iterator)) throw notificationError('Invalid notification action iterator.');
    const next = iterator.next;
    const out = [];
    for (;;) {
      const step = apply(next, iterator, []);
      if (!notificationObject(step)) throw notificationError('Invalid notification action iterator result.');
      if (step.done) return out;
      const item = step.value;
      if (!notificationObject(item)) throw notificationError('Invalid notification action.');
      const action = optionalString(item.action);
      if (action === undefined) throw notificationError('NotificationAction.action is required.');
      const icon = urlMember(optionalString(item.icon));
      const navigate = urlMember(optionalString(item.navigate));
      const title = optionalString(item.title);
      if (title === undefined) throw notificationError('NotificationAction.title is required.');
      if (out.length < 2) {
        const entry = { action, title };
        if (icon !== '') entry.icon = icon;
        if (navigate !== '') entry.navigate = navigate;
        out.push(freeze(entry));
      }
    }
  };
  const validLang = (lang) => {
    if (lang === '') return '';
    // Check BCP-47 well-formedness & validity; reject unregistered singletons like -1- or -a-.
    const beforePriv = lang.split(/-(?:x|X)(?:-|$)/)[0];
    if (/(?:^|-)(?![tuTU](?:-|$))[0-9a-zA-Z](?:-|$)/.test(beforePriv)) return '';
    try {
      Intl.getCanonicalLocales(lang);
      return lang;
    } catch (_) {
      return '';
    }
  };
  const isValidBcp47 = (tag) => {
    if (tag === '') return true;
    if (typeof tag !== 'string') return false;
    const parts = tag.split('-');
    if (parts.some((p) => !/^[A-Za-z0-9]{1,8}$/.test(p))) return false;
    let i = 0;
    if (!/^([A-Za-z]{2,3}|[A-Za-z]{5,8})$/.test(parts[i])) return false;
    const primaryLen = parts[i].length;
    i++;
    const seen = new Set();
    if (primaryLen <= 3) {
      let ext = 0;
      while (i < parts.length && ext < 3 && /^[A-Za-z]{3}$/.test(parts[i])) {
        const k = parts[i].toLowerCase();
        if (seen.has(k)) return false;
        seen.add(k);
        i++;
        ext++;
      }
    }
    if (i < parts.length && /^[A-Za-z]{4}$/.test(parts[i])) i++;
    if (i < parts.length && /^([A-Za-z]{2}|[0-9]{3})$/.test(parts[i])) i++;
    while (i < parts.length && /^([A-Za-z0-9]{5,8}|[0-9][A-Za-z0-9]{3})$/.test(parts[i])) {
      const k = parts[i].toLowerCase();
      if (seen.has(k)) return false;
      seen.add(k);
      i++;
    }
    while (i < parts.length && /^[tuTU]$/.test(parts[i])) {
      const k = parts[i].toLowerCase();
      if (seen.has(k)) return false;
      seen.add(k);
      i++;
      let n = 0;
      while (i < parts.length && /^[A-Za-z0-9]{2,8}$/.test(parts[i])) {
        i++;
        n++;
      }
      if (n === 0) return false;
    }
    if (i < parts.length && /^[xX]$/.test(parts[i])) {
      i++;
      if (i >= parts.length) return false;
      while (i < parts.length && /^[A-Za-z0-9]{1,8}$/.test(parts[i])) i++;
    }
    return i === parts.length;
  };
  class Notification extends EventTargetC {
    constructor(title, options = {}) {
      if (new.target === undefined) {
        throw new TypeErrorC("Failed to construct 'Notification': Please use the 'new' operator, this DOM object constructor cannot be called as a function.");
      }
      if (arguments.length === 0) throw notificationError('1 argument required, but only 0 present.');
      title = `${title}`;
      if (options === undefined || options === null) options = {};
      else if (typeof options !== 'object' && typeof options !== 'function') {
        throw notificationError("The provided value is not of type 'NotificationOptions'.");
      }
      // WebIDL converts dictionary members in lexicographic order before
      // the constructor steps, including the service-worker restriction.
      const actions = readActions(options.actions);
      const badge = optionalString(options.badge), body = stringMember(options.body), data = options.data;
      const rawDir = options.dir, dir = rawDir === undefined ? 'auto' : `${rawDir}`;
      if (!DIRECTIONS.includes(dir)) {
        throw notificationError(`Failed to read the 'dir' property from 'NotificationOptions': The provided value '${dir}' is not a valid enum value of type NotificationDirection.`);
      }
      const icon = optionalString(options.icon), image = optionalString(options.image), lang = validLang(stringMember(options.lang));
      const navigate = optionalString(options.navigate);
      const renotify = !!options.renotify, requireInteraction = !!options.requireInteraction;
      const rawSilent = options.silent, silent = rawSilent == null ? null : !!rawSilent;
      const tagName = stringMember(options.tag), rawTimestamp = options.timestamp;
      const timestamp = rawTimestamp === undefined ? undefined : +rawTimestamp;
      const rawVibrate = options.vibrate;
      const vibrate = rawVibrate === undefined ? [] :
        (rawVibrate !== null && typeof rawVibrate === 'object' ? Array.from(rawVibrate, Number) : [Number(rawVibrate)]);
      if (native.serviceWorker) {
        throw notificationError("Use ServiceWorkerRegistration.showNotification() in a service worker.");
      }
      if (silent === true && vibrate.length > 0) {
        throw notificationError('Silent notifications must not specify vibration patterns.');
      }
      if (renotify && tagName === '') {
        throw notificationError('Notifications which set the renotify flag must specify a non-empty tag.');
      }
      super();
      ownTag(this, 'Notification');
      const d = {
        title, dir, lang, body, navigate: urlMember(navigate), tag: tagName,
        image: urlMember(image), icon: urlMember(icon), badge: urlMember(badge),
        timestamp: timestamp === undefined ? DateC.now() : timestamp,
        renotify, silent, requireInteraction, actions: freeze(actions),
        data: data === undefined ? null : native.cloneNotificationData(data),
        handlers: { click: null, show: null, error: null, close: null },
        shown: false, closed: false, granted: false,
      };
      notificationData.set(this, d);
      const show = () => queueTask(() => {
        if (d.closed) return;
        const granted = notificationPermission() === 'granted';
        d.granted = granted;
        if (granted) {
          if (d.tag !== '') {
            const prev = notificationsByTag.get(d.tag);
            if (prev && prev !== this) {
              const pd = notificationData.get(prev);
              if (pd && !pd.closed) {
                pd.closed = true;
                prev.dispatchEvent(new EventC('close'));
              }
            }
            notificationsByTag.set(d.tag, this);
          }
          d.shown = true;
        }
        this.dispatchEvent(new EventC(granted ? 'show' : 'error'));
      });
      if (!native.worker && native.prerendering()) native.whenActivated(show);
      else show();
    }
    static get permission() {
      return notificationPermission();
    }
    static get maxActions() {
      return 2;
    }
    static requestPermission(callback = undefined) {
      const finish = () => {
        const state = notificationPermission();
        return new PromiseC((resolve) => {
          queueTask(() => {
            if (typeof callback === 'function') callback(state);
            resolve(state);
          });
        });
      };
      return !native.worker && native.prerendering() ? native.whenActivated(finish) : finish();
    }
    close() {
      const d = notificationData.get(this);
      if (d === undefined) throw new TypeErrorC("Failed to execute 'close' on 'Notification': Illegal invocation");
      if (d.closed) return;
      d.closed = true;
      if (d.tag !== '' && notificationsByTag.get(d.tag) === this) {
        notificationsByTag.delete(d.tag);
      }
      if (d.shown || d.granted || notificationPermission() === 'granted') queueTask(() => this.dispatchEvent(new EventC('close')));
    }
    get actions() {
      const d = notificationData.get(this);
      if (!d) throw illegalOp('actions', 'Notification');
      return d.actions;
    }
  }
  for (const key of ['title', 'dir', 'lang', 'body', 'navigate', 'tag', 'image', 'icon', 'badge', 'timestamp', 'renotify', 'silent', 'requireInteraction', 'data']) {
    const desc = O.getOwnPropertyDescriptor({
      get [key]() {
        const d = notificationData.get(this);
        if (d === undefined) throw illegalOp(key, 'Notification');
        return d[key];
      },
    }, key);
    desc.enumerable = true;
    defineProperty(Notification.prototype, key, desc);
  }
  for (const type of ['click', 'show', 'error', 'close']) {
    const prop = 'on' + type;
    const desc = O.getOwnPropertyDescriptor({
      get [prop]() {
        const d = notificationData.get(this);
        if (d === undefined) throw new TypeErrorC(`Failed to read the '${prop}' property from 'Notification': Illegal invocation`);
        return d.handlers[type];
      },
      set [prop](v) {
        const d = notificationData.get(this);
        if (d === undefined) throw new TypeErrorC(`Failed to set the '${prop}' property from 'Notification': Illegal invocation`);
        const had = d.handlers[type] !== null;
        d.handlers[type] = typeof v === 'function' || (v !== null && typeof v === 'object') ? v : null;
        if (!had && d.handlers[type] !== null && !d['installed_' + type]) {
          d['installed_' + type] = true;
          addListener.call(this, type, (e) => {
            const h = d.handlers[type];
            if (typeof h === 'function') h.call(this, e);
          });
        }
      },
    }, prop);
    desc.enumerable = true;
    defineProperty(Notification.prototype, prop, desc);
  }
  for (const k of O.getOwnPropertyNames(Notification.prototype)) {
    if (k === 'constructor') continue;
    const d = O.getOwnPropertyDescriptor(Notification.prototype, k);
    d.enumerable = true;
    defineProperty(Notification.prototype, k, d);
  }
  for (const k of ['permission', 'maxActions', 'requestPermission']) {
    const d = O.getOwnPropertyDescriptor(Notification, k);
    if (d) { d.enumerable = true; defineProperty(Notification, k, d); }
  }
  if (native.worker) delete Notification.requestPermission;
  tag(Notification, 'Notification');

  // WebIDL: operations and attributes of an interface are enumerable properties of its prototype, and an interface
  // without a constructor operation has an interface object of length 0 (these classes take a private token).
  const enumerateProto = (C) => {
    for (const k of O.getOwnPropertyNames(C.prototype)) {
      if (k === 'constructor') continue;
      const d = O.getOwnPropertyDescriptor(C.prototype, k);
      d.enumerable = true;
      defineProperty(C.prototype, k, d);
    }
  };
  const enumerate = (C, length = 0) => {
    enumerateProto(C);
    defineProperty(C, 'length', { value: length, configurable: true });
  };
  enumerateProto(ClipboardItem);
  enumerateProto(ClipboardChangeEvent);
  enumerate(Clipboard);
  // An `on<type>` EventHandler attribute of an EventTarget of this module; `records` maps each instance to
  // its `{ handler, installed }`. The accessors are made with computed names so they read `get on<type>`.
  const defineHandler = (C, type, records) => {
    const name = 'on' + type;
    const bad = (what) => new TypeErrorC(`Failed to ${what} the '${name}' property on '${C.name}': Illegal invocation`);
    const d = O.getOwnPropertyDescriptor({
      get [name]() {
        const r = records.get(this);
        if (r === undefined) throw bad('read');
        return r.handler;
      },
      set [name](v) {
        const r = records.get(this);
        if (r === undefined) throw bad('set');
        // EventHandler is a callback function type: anything that is not callable becomes null.
        r.handler = typeof v === 'function' ? v : null;
        if (r.handler !== null && !r.installed) {
          r.installed = true;
          addListener.call(this, type, (e) => {
            const h = r.handler;
            if (h !== null) h.call(this, e);
          });
        }
      },
    }, name);
    d.enumerable = true;
    defineProperty(C.prototype, name, d);
  };
  const illegalOp = (what, iface) => new TypeErrorC(`Failed to execute '${what}' on '${iface}': Illegal invocation`);

  // Keyboard Lock (https://wicg.github.io/keyboard-lock/) and Keyboard Map (https://wicg.github.io/keyboard-map/).
  // A headless Pyro has no shell that claims keys (Escape, F11, Ctrl+W, ...): every key already reaches the page, so a
  // lock request is the promise state machine the spec defines plus the set of locked codes it records, exactly what
  // headless Chrome reports. The layout is the US layout Pyro's own key dispatcher types (pyro-cdp engine/keyboard.rs),
  // printable keys only, as Chrome reports them.
  const LAYOUT = (() => {
    const entries = [];
    for (const c of 'abcdefghijklmnopqrstuvwxyz') entries.push(['Key' + c.toUpperCase(), c]);
    for (const c of '0123456789') entries.push(['Digit' + c, c]);
    entries.push(['Backquote', '`'], ['Minus', '-'], ['Equal', '='], ['BracketLeft', '['], ['BracketRight', ']'],
      ['Backslash', '\\'], ['Semicolon', ';'], ['Quote', "'"], ['Comma', ','], ['Period', '.'], ['Slash', '/']);
    return entries;
  })();
  const MapC = Map;
  const mapData = new WeakMap();
  const mapOf = (self, what) => {
    const m = mapData.get(self);
    if (m === undefined) throw illegalOp(what, 'KeyboardLayoutMap');
    return m;
  };
  class KeyboardLayoutMap {
    constructor(t, entries) {
      if (t !== token) throw illegal('KeyboardLayoutMap');
      mapData.set(this, new MapC(entries));
    }
    get size() {
      return mapOf(this, 'size').size;
    }
    entries() {
      return mapOf(this, 'entries').entries();
    }
    keys() {
      return mapOf(this, 'keys').keys();
    }
    values() {
      return mapOf(this, 'values').values();
    }
    forEach(callback, thisArg = undefined) {
      const m = mapOf(this, 'forEach');
      if (arguments.length === 0) throw new TypeErrorC("Failed to execute 'forEach' on 'KeyboardLayoutMap': 1 argument required, but only 0 present.");
      if (typeof callback !== 'function') throw new TypeErrorC("Failed to execute 'forEach' on 'KeyboardLayoutMap': The callback provided as parameter 1 is not a function.");
      for (const [k, v] of m) callback.call(thisArg, v, k, this);
    }
    get(key) {
      const m = mapOf(this, 'get');
      if (arguments.length === 0) throw new TypeErrorC("Failed to execute 'get' on 'KeyboardLayoutMap': 1 argument required, but only 0 present.");
      return m.get(`${key}`);
    }
    has(key) {
      const m = mapOf(this, 'has');
      if (arguments.length === 0) throw new TypeErrorC("Failed to execute 'has' on 'KeyboardLayoutMap': 1 argument required, but only 0 present.");
      return m.has(`${key}`);
    }
  }
  defineProperty(KeyboardLayoutMap.prototype, Symbol.iterator, {
    value: KeyboardLayoutMap.prototype.entries, writable: true, configurable: true,
  });
  enumerate(KeyboardLayoutMap);
  tag(KeyboardLayoutMap, 'KeyboardLayoutMap');

  const keyboardData = new WeakMap();
  // WebIDL `sequence<DOMString>` (a string, null or a non-iterable object is no sequence).
  const keyCodesOf = (v) => {
    if (v === null || typeof v !== 'object' || typeof v[Symbol.iterator] !== 'function') {
      throw new TypeErrorC("Failed to execute 'lock' on 'Keyboard': The provided value cannot be converted to a sequence.");
    }
    const out = [];
    for (const code of v) out.push(`${code}`);
    return out;
  };
  class Keyboard extends EventTargetC {
    constructor(t) {
      if (t !== token) throw illegal('Keyboard');
      super();
      ownTag(this, 'Keyboard');
      // locked: the codes of the settled request (null: none; an empty set: every key); request: the pending
      // lock() ({ reject, cancelled }), map: the getLayoutMap() promise while it is pending.
      keyboardData.set(this, { handler: null, installed: false, locked: null, request: null, map: null });
    }
    // Keyboard Lock: "lock keyboard" and the outermost-frame rule (the request may only come from the document of a
    // top-level browsing context that is fully active).
    lock(keyCodes = []) {
      const d = keyboardData.get(this);
      if (d === undefined) return rejected(illegalOp('lock', 'Keyboard'));
      let codes;
      try {
        codes = keyCodesOf(keyCodes);
      } catch (e) {
        return rejected(e);
      }
      if (!native.active() || !native.topLevel()) {
        return rejected(new DOMExceptionC("Failed to execute 'lock' on 'Keyboard': lock() may only be called from the outermost main frame.", 'InvalidStateError'));
      }
      // A newer request supersedes the pending one (which is rejected, as Chrome does).
      const previous = d.request;
      d.request = null;
      if (previous !== null) previous.reject(new DOMExceptionC('This request was superseded by a subsequent lock() call.', 'AbortError'));
      return new PromiseC((resolve, reject) => {
        const request = { reject, cancelled: false };
        d.request = request;
        if (native.setKeyboardLock) native.setKeyboardLock(true);
        // The request is applied after the calling script, so a second lock() in the same task finds the first
        // one still pending.
        resolved().then(() => {
          if (d.request !== request) return;
          d.request = null;
          if (!request.cancelled) d.locked = new Set(codes);
          resolve(undefined);
        });
      });
    }
    // "Cancel keyboard lock": the locked codes go; a request still pending resolves but is not applied.
    unlock() {
      const d = keyboardData.get(this);
      if (d === undefined) throw illegalOp('unlock', 'Keyboard');
      if (d.request !== null) d.request.cancelled = true;
      d.locked = null;
      if (native.setKeyboardLock) native.setKeyboardLock(false);
    }
    // Keyboard Map: every document that may use `keyboard-map` (the default allowlist is 'self': a cross-origin frame
    // needs `allow="keyboard-map"`); concurrent calls get the same pending promise.
    getLayoutMap() {
      const d = keyboardData.get(this);
      if (d === undefined) return rejected(illegalOp('getLayoutMap', 'Keyboard'));
      if (!native.active()) {
        return rejected(new DOMExceptionC("Failed to execute 'getLayoutMap' on 'Keyboard': The document is not fully active.", 'InvalidStateError'));
      }
      if (!native.policy('keyboard-map')) {
        return rejected(new DOMExceptionC("Failed to execute 'getLayoutMap' on 'Keyboard': getLayoutMap() must be called from a top-level browsing context or allowed by the permissions policy.", 'SecurityError'));
      }
      if (d.map === null) {
        const promise = new PromiseC((resolve) => {
          resolved().then(() => {
            d.map = null;
            resolve(new KeyboardLayoutMap(token, LAYOUT));
          });
        });
        d.map = promise;
      }
      return d.map;
    }
  }
  defineHandler(Keyboard, 'layoutchange', keyboardData);
  enumerate(Keyboard);
  tag(Keyboard, 'Keyboard');

  // Virtual Keyboard API (https://w3c.github.io/virtual-keyboard/): there is no on-screen keyboard on a headless
  // desktop, so (as in headless Chrome) its geometry is the empty rect at the origin and show()/hide() have no keyboard
  // to move. `overlaysContent` is the page's opt-in; without a keyboard the env(keyboard-inset-*) values stay 0.
  const virtualData = new WeakMap();
  class VirtualKeyboard extends EventTargetC {
    constructor(t) {
      if (t !== token) throw illegal('VirtualKeyboard');
      super();
      ownTag(this, 'VirtualKeyboard');
      virtualData.set(this, { handler: null, installed: false, overlays: false });
    }
    get boundingRect() {
      if (!virtualData.has(this)) throw new TypeErrorC("Failed to read the 'boundingRect' property from 'VirtualKeyboard': Illegal invocation");
      return new DOMRect(0, 0, 0, 0);
    }
    get overlaysContent() {
      const d = virtualData.get(this);
      if (d === undefined) throw new TypeErrorC("Failed to read the 'overlaysContent' property from 'VirtualKeyboard': Illegal invocation");
      return d.overlays;
    }
    set overlaysContent(v) {
      const d = virtualData.get(this);
      if (d === undefined) throw new TypeErrorC("Failed to set the 'overlaysContent' property on 'VirtualKeyboard': Illegal invocation");
      d.overlays = !!v;
    }
    show() {
      if (!virtualData.has(this)) throw illegalOp('show', 'VirtualKeyboard');
    }
    hide() {
      if (!virtualData.has(this)) throw illegalOp('hide', 'VirtualKeyboard');
    }
  }
  defineHandler(VirtualKeyboard, 'geometrychange', virtualData);
  enumerate(VirtualKeyboard);
  tag(VirtualKeyboard, 'VirtualKeyboard');

  // Delegated Ink Trail API (https://wicg.github.io/ink-enhancement/)
  const presenterData = new WeakMap();
  class DelegatedInkTrailPresenter {
    constructor(t, area) {
      if (t !== token) throw illegal('DelegatedInkTrailPresenter');
      ownTag(this, 'DelegatedInkTrailPresenter');
      presenterData.set(this, { area: area ?? null });
    }
    get presentationArea() {
      const d = presenterData.get(this);
      if (d === undefined) throw new TypeErrorC("Failed to read the 'presentationArea' property from 'DelegatedInkTrailPresenter': Illegal invocation");
      return d.area;
    }
    get expectedImprovement() {
      if (!presenterData.has(this)) throw new TypeErrorC("Failed to read the 'expectedImprovement' property from 'DelegatedInkTrailPresenter': Illegal invocation");
      return 0;
    }
    updateInkTrailStartPoint(evt, style) {
      const d = presenterData.get(this);
      if (d === undefined) throw illegalOp('updateInkTrailStartPoint', 'DelegatedInkTrailPresenter');
      if (arguments.length < 2) throw new TypeErrorC("Failed to execute 'updateInkTrailStartPoint' on 'DelegatedInkTrailPresenter': 2 arguments required.");
      if (!(evt instanceof globalThis.PointerEvent)) {
        throw new TypeErrorC("Failed to execute 'updateInkTrailStartPoint' on 'DelegatedInkTrailPresenter': parameter 1 is not of type 'PointerEvent'.");
      }
      if (!evt.isTrusted) {
        throw new DOMExceptionC("Failed to execute 'updateInkTrailStartPoint' on 'DelegatedInkTrailPresenter': PointerEvent is not trusted.", 'NotAllowedError');
      }
      if (style === null || typeof style !== 'object') {
        throw new TypeErrorC("Failed to execute 'updateInkTrailStartPoint' on 'DelegatedInkTrailPresenter': parameter 2 is not of type 'InkTrailStyle'.");
      }
      const color = style.color === undefined ? '' : String(style.color);
      const diameter = Number(style.diameter);
      if (!Number.isFinite(diameter)) {
        throw new TypeErrorC("Failed to execute 'updateInkTrailStartPoint' on 'DelegatedInkTrailPresenter': diameter is non-finite.");
      }
      if (diameter <= 0) {
        throw new DOMExceptionC("Failed to execute 'updateInkTrailStartPoint' on 'DelegatedInkTrailPresenter': diameter must be greater than 0.", 'NotSupportedError');
      }
      if (typeof globalThis.CSS?.supports === 'function' && !globalThis.CSS.supports('color', color)) {
        throw new TypeErrorC("Failed to execute 'updateInkTrailStartPoint' on 'DelegatedInkTrailPresenter': invalid color.");
      }
      if (d.area !== null && !d.area.isConnected) return;
    }
  }
  enumerate(DelegatedInkTrailPresenter);
  tag(DelegatedInkTrailPresenter, 'DelegatedInkTrailPresenter');

  const inkData = new WeakMap();
  class Ink {
    constructor(t) {
      if (t !== token) throw illegal('Ink');
      ownTag(this, 'Ink');
      inkData.set(this, true);
    }
    requestPresenter(param) {
      if (!inkData.has(this)) return rejected(illegalOp('requestPresenter', 'Ink'));
      if (param !== undefined && param !== null && typeof param !== 'object') {
        return rejected(new TypeErrorC("Failed to execute 'requestPresenter' on 'Ink': parameter 1 is not an object."));
      }
      const area = param == null ? null : (param.presentationArea ?? null);
      if (area !== null) {
        if (!(area instanceof globalThis.Element)) {
          return rejected(new TypeErrorC("Failed to execute 'requestPresenter' on 'Ink': presentationArea is not an Element."));
        }
        if (!area.isConnected) {
          return rejected(new DOMExceptionC("Failed to execute 'requestPresenter' on 'Ink': presentationArea is not connected to the document.", 'NotAllowedError'));
        }
      }
      return resolved(new DelegatedInkTrailPresenter(token, area));
    }
  }
  enumerate(Ink);
  tag(Ink, 'Ink');

  // EyeDropper API (https://wicg.github.io/eyedropper-api/)
  class EyeDropper {
    constructor() {
      ownTag(this, 'EyeDropper');
    }
    open(options = undefined) {
      if (!(this instanceof EyeDropper)) return rejected(illegalOp('open', 'EyeDropper'));
      if (options !== undefined && options !== null && typeof options !== 'object') {
        return rejected(new TypeErrorC("Failed to execute 'open' on 'EyeDropper': parameter 1 is not an object."));
      }
      return rejected(new DOMExceptionC('EyeDropper requires user activation.', 'NotAllowedError'));
    }
  }
  enumerate(EyeDropper);
  tag(EyeDropper, 'EyeDropper');

  // Web Speech API (https://webaudio.github.io/web-speech-api/)
  function speechHandler(proto, type, brand, iface) {
    const map = new WeakMap();
    const attr = 'on' + type;
    const desc = O.getOwnPropertyDescriptor({
      get [attr]() {
        if (!brand.has(this)) throw illegalOp(attr, iface);
        return map.get(this)?.value ?? null;
      },
      set [attr](v) {
        if (!brand.has(this)) throw illegalOp(attr, iface);
        const old = map.get(this);
        if (typeof v !== 'function' && !(v !== null && typeof v === 'object')) {
          if (old) {
            this.removeEventListener(type, old.fn);
            map.delete(this);
          }
        } else if (old) {
          old.value = v;
        } else {
          const entry = {
            value: v,
            fn: (e) => (typeof entry.value === 'function' ? entry.value.call(this, e) : undefined),
          };
          map.set(this, entry);
          this.addEventListener(type, entry.fn);
        }
      },
    }, attr);
    desc.enumerable = true;
    desc.configurable = true;
    defineProperty(proto, attr, desc);
  }

  const grammarData = new WeakMap();
  class SpeechGrammar {
    constructor() {
      ownTag(this, 'SpeechGrammar');
      grammarData.set(this, { src: '', weight: 1 });
    }
    get src() {
      const d = grammarData.get(this);
      if (!d) throw illegalOp('src', 'SpeechGrammar');
      return d.src;
    }
    set src(v) {
      const d = grammarData.get(this);
      if (!d) throw illegalOp('src', 'SpeechGrammar');
      d.src = String(v);
    }
    get weight() {
      const d = grammarData.get(this);
      if (!d) throw illegalOp('weight', 'SpeechGrammar');
      return d.weight;
    }
    set weight(v) {
      const d = grammarData.get(this);
      if (!d) throw illegalOp('weight', 'SpeechGrammar');
      d.weight = Number(v);
    }
  }
  enumerate(SpeechGrammar);
  tag(SpeechGrammar, 'SpeechGrammar');

  const grammarListData = new WeakMap();
  class SpeechGrammarList {
    constructor() {
      ownTag(this, 'SpeechGrammarList');
      grammarListData.set(this, []);
    }
    get length() {
      const list = grammarListData.get(this);
      if (!list) throw illegalOp('length', 'SpeechGrammarList');
      return list.length;
    }
    item(index) {
      const list = grammarListData.get(this);
      if (!list) throw illegalOp('item', 'SpeechGrammarList');
      if (arguments.length < 1) {
        throw new TypeErrorC("Failed to execute 'item' on 'SpeechGrammarList': 1 argument required, but only 0 present.");
      }
      const i = index >>> 0;
      return i < list.length ? list[i] : null;
    }
    addFromUri(src, weight = 1) {
      const list = grammarListData.get(this);
      if (!list) throw illegalOp('addFromUri', 'SpeechGrammarList');
      if (arguments.length < 1) {
        throw new TypeErrorC("Failed to execute 'addFromUri' on 'SpeechGrammarList': 1 argument required, but only 0 present.");
      }
      const g = new SpeechGrammar();
      g.src = String(src);
      g.weight = weight === undefined ? 1 : Number(weight);
      const idx = list.length;
      list.push(g);
      this[idx] = g;
    }
    addFromString(string, weight = 1) {
      const list = grammarListData.get(this);
      if (!list) throw illegalOp('addFromString', 'SpeechGrammarList');
      if (arguments.length < 1) {
        throw new TypeErrorC("Failed to execute 'addFromString' on 'SpeechGrammarList': 1 argument required, but only 0 present.");
      }
      const g = new SpeechGrammar();
      g.src = 'data:application/xml,' + encodeURIComponent(String(string));
      g.weight = weight === undefined ? 1 : Number(weight);
      const idx = list.length;
      list.push(g);
      this[idx] = g;
    }
    [Symbol.iterator]() {
      const list = grammarListData.get(this);
      if (!list) throw illegalOp(Symbol.iterator, 'SpeechGrammarList');
      return list[Symbol.iterator]();
    }
  }
  enumerate(SpeechGrammarList);
  tag(SpeechGrammarList, 'SpeechGrammarList');

  const SPEECH_RECO_ERRORS = new Set([
    'no-speech', 'aborted', 'audio-capture', 'network',
    'not-allowed', 'service-not-allowed', 'language-not-supported', 'phrases-not-supported',
  ]);
  const recoErrorData = new WeakMap();
  class SpeechRecognitionErrorEvent extends EventC {
    constructor(type, init) {
      if (arguments.length < 2) {
        throw new TypeErrorC(`Failed to construct 'SpeechRecognitionErrorEvent': 2 arguments required, but only ${arguments.length} present.`);
      }
      if (init === null || init === undefined || typeof init !== 'object') {
        throw new TypeErrorC("Failed to construct 'SpeechRecognitionErrorEvent': parameter 2 is not of type 'SpeechRecognitionErrorEventInit'.");
      }
      const err = init.error;
      if (err === undefined || !SPEECH_RECO_ERRORS.has(String(err))) {
        throw new TypeErrorC(`Failed to construct 'SpeechRecognitionErrorEvent': Failed to read the 'error' property from 'SpeechRecognitionErrorEventInit': The provided value '${err}' is not a valid enum value of type SpeechRecognitionErrorCode.`);
      }
      super(type, init);
      ownTag(this, 'SpeechRecognitionErrorEvent');
      const error = String(err);
      const message = init.message !== undefined ? String(init.message) : '';
      recoErrorData.set(this, { error, message });
    }
    get error() {
      const d = recoErrorData.get(this);
      if (!d) throw illegalOp('error', 'SpeechRecognitionErrorEvent');
      return d.error;
    }
    get message() {
      const d = recoErrorData.get(this);
      if (!d) throw illegalOp('message', 'SpeechRecognitionErrorEvent');
      return d.message;
    }
  }
  enumerate(SpeechRecognitionErrorEvent, 2);
  tag(SpeechRecognitionErrorEvent, 'SpeechRecognitionErrorEvent');

  const recoAltData = new WeakMap();
  class SpeechRecognitionAlternative {
    constructor(...args) {
      if (args[0] !== token) throw illegal('SpeechRecognitionAlternative');
      ownTag(this, 'SpeechRecognitionAlternative');
      const opts = args[1] || {};
      recoAltData.set(this, {
        transcript: opts.transcript ?? '',
        confidence: opts.confidence ?? 0,
      });
    }
    get transcript() {
      const d = recoAltData.get(this);
      if (!d) throw illegalOp('transcript', 'SpeechRecognitionAlternative');
      return d.transcript;
    }
    get confidence() {
      const d = recoAltData.get(this);
      if (!d) throw illegalOp('confidence', 'SpeechRecognitionAlternative');
      return d.confidence;
    }
  }
  enumerate(SpeechRecognitionAlternative);
  tag(SpeechRecognitionAlternative, 'SpeechRecognitionAlternative');

  const recoResultData = new WeakMap();
  class SpeechRecognitionResult {
    constructor(...args) {
      if (args[0] !== token) throw illegal('SpeechRecognitionResult');
      ownTag(this, 'SpeechRecognitionResult');
      const opts = args[1] || {};
      const items = opts.items || [];
      recoResultData.set(this, {
        items,
        isFinal: Boolean(opts.isFinal),
        speechStartTime: opts.speechStartTime ?? 0,
        speechEndTime: opts.speechEndTime ?? 0,
      });
      for (let i = 0; i < items.length; i++) this[i] = items[i];
    }
    get length() {
      const d = recoResultData.get(this);
      if (!d) throw illegalOp('length', 'SpeechRecognitionResult');
      return d.items.length;
    }
    item(index) {
      const d = recoResultData.get(this);
      if (!d) throw illegalOp('item', 'SpeechRecognitionResult');
      const i = index >>> 0;
      return i < d.items.length ? d.items[i] : null;
    }
    get isFinal() {
      const d = recoResultData.get(this);
      if (!d) throw illegalOp('isFinal', 'SpeechRecognitionResult');
      return d.isFinal;
    }
    get speechStartTime() {
      const d = recoResultData.get(this);
      if (!d) throw illegalOp('speechStartTime', 'SpeechRecognitionResult');
      return d.speechStartTime;
    }
    get speechEndTime() {
      const d = recoResultData.get(this);
      if (!d) throw illegalOp('speechEndTime', 'SpeechRecognitionResult');
      return d.speechEndTime;
    }
    [Symbol.iterator]() {
      const d = recoResultData.get(this);
      if (!d) throw illegalOp(Symbol.iterator, 'SpeechRecognitionResult');
      return d.items[Symbol.iterator]();
    }
  }
  enumerate(SpeechRecognitionResult);
  tag(SpeechRecognitionResult, 'SpeechRecognitionResult');

  const recoResultListData = new WeakMap();
  class SpeechRecognitionResultList {
    constructor(...args) {
      if (args[0] !== token) throw illegal('SpeechRecognitionResultList');
      ownTag(this, 'SpeechRecognitionResultList');
      const list = args[1] || [];
      recoResultListData.set(this, list);
      for (let i = 0; i < list.length; i++) this[i] = list[i];
    }
    get length() {
      const list = recoResultListData.get(this);
      if (!list) throw illegalOp('length', 'SpeechRecognitionResultList');
      return list.length;
    }
    item(index) {
      const list = recoResultListData.get(this);
      if (!list) throw illegalOp('item', 'SpeechRecognitionResultList');
      const i = index >>> 0;
      return i < list.length ? list[i] : null;
    }
    [Symbol.iterator]() {
      const list = recoResultListData.get(this);
      if (!list) throw illegalOp(Symbol.iterator, 'SpeechRecognitionResultList');
      return list[Symbol.iterator]();
    }
  }
  enumerate(SpeechRecognitionResultList);
  tag(SpeechRecognitionResultList, 'SpeechRecognitionResultList');

  const recoEventData = new WeakMap();
  class SpeechRecognitionEvent extends EventC {
    constructor(type, init) {
      if (arguments.length < 2) {
        throw new TypeErrorC(`Failed to construct 'SpeechRecognitionEvent': 2 arguments required, but only ${arguments.length} present.`);
      }
      if (init === null || init === undefined || typeof init !== 'object') {
        throw new TypeErrorC("Failed to construct 'SpeechRecognitionEvent': parameter 2 is not of type 'SpeechRecognitionEventInit'.");
      }
      const results = init.results;
      if (!recoResultListData.has(results)) {
        throw new TypeErrorC("Failed to construct 'SpeechRecognitionEvent': Failed to read the 'results' property from 'SpeechRecognitionEventInit': Failed to convert value to 'SpeechRecognitionResultList'.");
      }
      super(type, init);
      ownTag(this, 'SpeechRecognitionEvent');
      recoEventData.set(this, {
        resultIndex: init.resultIndex === undefined ? 0 : (init.resultIndex >>> 0),
        results,
      });
    }
    get resultIndex() {
      const d = recoEventData.get(this);
      if (!d) throw illegalOp('resultIndex', 'SpeechRecognitionEvent');
      return d.resultIndex;
    }
    get results() {
      const d = recoEventData.get(this);
      if (!d) throw illegalOp('results', 'SpeechRecognitionEvent');
      return d.results;
    }
  }
  enumerate(SpeechRecognitionEvent, 2);
  tag(SpeechRecognitionEvent, 'SpeechRecognitionEvent');

  const recoPhraseData = new WeakMap();
  class SpeechRecognitionPhrase {
    constructor(phrase, boost = 1.0) {
      if (arguments.length < 1) {
        throw new TypeErrorC("Failed to construct 'SpeechRecognitionPhrase': 1 argument required, but only 0 present.");
      }
      const b = boost === undefined ? 1.0 : Number(boost);
      if (!Number.isFinite(b)) {
        throw new TypeErrorC("Failed to construct 'SpeechRecognitionPhrase': The provided float value is non-finite.");
      }
      ownTag(this, 'SpeechRecognitionPhrase');
      recoPhraseData.set(this, { phrase: String(phrase), boost: b });
    }
    get phrase() {
      const d = recoPhraseData.get(this);
      if (!d) throw illegalOp('phrase', 'SpeechRecognitionPhrase');
      return d.phrase;
    }
    get boost() {
      const d = recoPhraseData.get(this);
      if (!d) throw illegalOp('boost', 'SpeechRecognitionPhrase');
      return d.boost;
    }
  }
  enumerate(SpeechRecognitionPhrase, 1);
  tag(SpeechRecognitionPhrase, 'SpeechRecognitionPhrase');

  const installedOnDeviceSpeechLangs = new Set();
  const parseRecognitionOptions = (options, op) => {
    if (options === null || options === undefined || typeof options !== 'object') {
      throw new TypeErrorC(`Failed to execute '${op}' on 'SpeechRecognition': 1 argument required.`);
    }
    if (!iterable(options.langs)) {
      throw new TypeErrorC(`Failed to execute '${op}' on 'SpeechRecognition': Failed to read the 'langs' property from 'SpeechRecognitionOptions': Required member is undefined.`);
    }
    const langs = [];
    for (const raw of options.langs) {
      const tagStr = String(raw);
      if (!tagStr || /\s/.test(tagStr)) {
        throw new DOMExceptionC(`Invalid BCP-47 language tag '${tagStr}'.`, 'SyntaxError');
      }
      try {
        Intl.getCanonicalLocales(tagStr);
      } catch (_e) {
        throw new DOMExceptionC(`Invalid BCP-47 language tag '${tagStr}'.`, 'SyntaxError');
      }
      langs.push(tagStr);
    }
    return {
      langs,
      processLocally: Boolean(options.processLocally),
      quality: options.quality === undefined ? 'command' : String(options.quality),
    };
  };

  const recoData = new WeakMap();
  class SpeechRecognition extends EventTargetC {
    constructor() {
      super();
      ownTag(this, 'SpeechRecognition');
      recoData.set(this, {
        grammars: new SpeechGrammarList(),
        lang: '',
        continuous: false,
        interimResults: false,
        unspokenPunctuation: false,
        maxAlternatives: 1,
        processLocally: false,
        phrases: [],
        started: false,
      });
    }
    get grammars() {
      const d = recoData.get(this);
      if (!d) throw illegalOp('grammars', 'SpeechRecognition');
      return d.grammars;
    }
    set grammars(v) {
      const d = recoData.get(this);
      if (!d) throw illegalOp('grammars', 'SpeechRecognition');
      if (!grammarListData.has(v)) throw new TypeErrorC("Failed to set the 'grammars' property on 'SpeechRecognition': Failed to convert value to 'SpeechGrammarList'.");
      d.grammars = v;
    }
    get lang() {
      const d = recoData.get(this);
      if (!d) throw illegalOp('lang', 'SpeechRecognition');
      return d.lang;
    }
    set lang(v) {
      const d = recoData.get(this);
      if (!d) throw illegalOp('lang', 'SpeechRecognition');
      d.lang = String(v);
    }
    get continuous() {
      const d = recoData.get(this);
      if (!d) throw illegalOp('continuous', 'SpeechRecognition');
      return d.continuous;
    }
    set continuous(v) {
      const d = recoData.get(this);
      if (!d) throw illegalOp('continuous', 'SpeechRecognition');
      d.continuous = Boolean(v);
    }
    get interimResults() {
      const d = recoData.get(this);
      if (!d) throw illegalOp('interimResults', 'SpeechRecognition');
      return d.interimResults;
    }
    set interimResults(v) {
      const d = recoData.get(this);
      if (!d) throw illegalOp('interimResults', 'SpeechRecognition');
      d.interimResults = Boolean(v);
    }
    get unspokenPunctuation() {
      const d = recoData.get(this);
      if (!d) throw illegalOp('unspokenPunctuation', 'SpeechRecognition');
      return d.unspokenPunctuation;
    }
    set unspokenPunctuation(v) {
      const d = recoData.get(this);
      if (!d) throw illegalOp('unspokenPunctuation', 'SpeechRecognition');
      d.unspokenPunctuation = Boolean(v);
    }
    get maxAlternatives() {
      const d = recoData.get(this);
      if (!d) throw illegalOp('maxAlternatives', 'SpeechRecognition');
      return d.maxAlternatives;
    }
    set maxAlternatives(v) {
      const d = recoData.get(this);
      if (!d) throw illegalOp('maxAlternatives', 'SpeechRecognition');
      d.maxAlternatives = v >>> 0;
    }
    get processLocally() {
      const d = recoData.get(this);
      if (!d) throw illegalOp('processLocally', 'SpeechRecognition');
      return d.processLocally;
    }
    set processLocally(v) {
      const d = recoData.get(this);
      if (!d) throw illegalOp('processLocally', 'SpeechRecognition');
      d.processLocally = Boolean(v);
    }
    get phrases() {
      const d = recoData.get(this);
      if (!d) throw illegalOp('phrases', 'SpeechRecognition');
      return d.phrases;
    }
    set phrases(v) {
      const d = recoData.get(this);
      if (!d) throw illegalOp('phrases', 'SpeechRecognition');
      d.phrases = Array.from(v);
    }
    start(audioTrack = undefined) {
      void audioTrack;
      const d = recoData.get(this);
      if (!d) throw illegalOp('start', 'SpeechRecognition');
      if (!native.active()) {
        throw new DOMExceptionC("Failed to execute 'start' on 'SpeechRecognition': The document is not fully active.", 'InvalidStateError');
      }
      if (d.started) {
        throw new DOMExceptionC("Failed to execute 'start' on 'SpeechRecognition': recognition has already started.", 'InvalidStateError');
      }
      d.started = true;
      const self = this;
      globalThis.setTimeout(() => {
        if (!d.started) return;
        self.dispatchEvent(new EventC('start'));
        globalThis.setTimeout(() => {
          if (!d.started) return;
          self.dispatchEvent(new SpeechRecognitionErrorEvent('error', { error: 'audio-capture', message: '' }));
        }, 0);
      }, 0);
    }
    stop() {
      const d = recoData.get(this);
      if (!d) throw illegalOp('stop', 'SpeechRecognition');
      if (!d.started) return;
      d.started = false;
      const self = this;
      globalThis.setTimeout(() => {
        self.dispatchEvent(new EventC('end'));
      }, 0);
    }
    abort() {
      const d = recoData.get(this);
      if (!d) throw illegalOp('abort', 'SpeechRecognition');
      if (!d.started) return;
      d.started = false;
      const self = this;
      globalThis.setTimeout(() => {
        self.dispatchEvent(new EventC('end'));
      }, 0);
    }
    static available(options) {
      if (arguments.length < 1) {
        return rejected(new TypeErrorC("Failed to execute 'available' on 'SpeechRecognition': 1 argument required, but only 0 present."));
      }
      let parsed;
      try {
        parsed = parseRecognitionOptions(options, 'available');
      } catch (e) {
        return rejected(e);
      }
      if (!native.active()) {
        return rejected(new DOMExceptionC("Failed to execute 'available' on 'SpeechRecognition': The document is not fully active.", 'InvalidStateError'));
      }
      const cross = native.crossOriginSubframe();
      const policyOk = native.onDeviceSpeechAllowed();
      return new PromiseC((resolve) => {
        globalThis.setTimeout(() => {
          if (parsed.processLocally && (cross || !policyOk)) {
            resolve('unavailable');
          } else if (!parsed.processLocally || parsed.langs.length === 0) {
            resolve('available');
          } else {
            const allInstalled = parsed.langs.every((l) => installedOnDeviceSpeechLangs.has(l.split('-')[0].toLowerCase()));
            resolve(allInstalled ? 'available' : 'downloadable');
          }
        }, 0);
      });
    }
    static install(options) {
      if (arguments.length < 1) {
        return rejected(new TypeErrorC("Failed to execute 'install' on 'SpeechRecognition': 1 argument required, but only 0 present."));
      }
      let parsed;
      try {
        parsed = parseRecognitionOptions(options, 'install');
      } catch (e) {
        return rejected(e);
      }
      if (!native.active()) {
        return rejected(new DOMExceptionC("Failed to execute 'install' on 'SpeechRecognition': The document is not fully active.", 'InvalidStateError'));
      }
      if (parsed.processLocally) {
        if (native.crossOriginSubframe()) {
          return rejected(new DOMExceptionC("Failed to execute 'install' on 'SpeechRecognition': On-device speech recognition cannot be installed in a cross-origin iframe.", 'NotAllowedError'));
        }
        if (!native.onDeviceSpeechAllowed()) {
          return rejected(new DOMExceptionC("Failed to execute 'install' on 'SpeechRecognition': Access to the feature 'on-device-speech-recognition' is disallowed by permissions policy.", 'NotAllowedError'));
        }
        const allInstalled = parsed.langs.every((l) => installedOnDeviceSpeechLangs.has(l.split('-')[0].toLowerCase()));
        if (!allInstalled && !native.hasActivation()) {
          return rejected(new DOMExceptionC("Failed to execute 'install' on 'SpeechRecognition': Must be handling a user gesture to install on-device speech recognition.", 'NotAllowedError'));
        }
        for (const l of parsed.langs) installedOnDeviceSpeechLangs.add(l.split('-')[0].toLowerCase());
      }
      return new PromiseC((resolve) => {
        globalThis.setTimeout(() => resolve(true), 0);
      });
    }
  }
  for (const ev of ['audiostart', 'soundstart', 'speechstart', 'speechend', 'soundend', 'audioend', 'result', 'nomatch', 'error', 'start', 'end']) {
    speechHandler(SpeechRecognition.prototype, ev, recoData, 'SpeechRecognition');
  }
  enumerate(SpeechRecognition);
  for (const k of ['available', 'install']) {
    const d = O.getOwnPropertyDescriptor(SpeechRecognition, k);
    if (d) { d.enumerable = true; defineProperty(SpeechRecognition, k, d); }
  }
  tag(SpeechRecognition, 'SpeechRecognition');

  const utteranceData = new WeakMap();
  class SpeechSynthesisUtterance extends EventTargetC {
    constructor(text = undefined) {
      super();
      ownTag(this, 'SpeechSynthesisUtterance');
      utteranceData.set(this, {
        text: text === undefined ? '' : String(text),
        lang: '',
        voice: null,
        volume: 1,
        rate: 1,
        pitch: 1,
      });
    }
    get text() {
      const d = utteranceData.get(this);
      if (!d) throw illegalOp('text', 'SpeechSynthesisUtterance');
      return d.text;
    }
    set text(v) {
      const d = utteranceData.get(this);
      if (!d) throw illegalOp('text', 'SpeechSynthesisUtterance');
      d.text = String(v);
    }
    get lang() {
      const d = utteranceData.get(this);
      if (!d) throw illegalOp('lang', 'SpeechSynthesisUtterance');
      return d.lang;
    }
    set lang(v) {
      const d = utteranceData.get(this);
      if (!d) throw illegalOp('lang', 'SpeechSynthesisUtterance');
      d.lang = String(v);
    }
    get voice() {
      const d = utteranceData.get(this);
      if (!d) throw illegalOp('voice', 'SpeechSynthesisUtterance');
      return d.voice;
    }
    set voice(v) {
      const d = utteranceData.get(this);
      if (!d) throw illegalOp('voice', 'SpeechSynthesisUtterance');
      if (v !== null && v !== undefined && !speechVoiceData.has(v)) {
        throw new TypeErrorC("Failed to set the 'voice' property on 'SpeechSynthesisUtterance': Failed to convert value to 'SpeechSynthesisVoice'.");
      }
      d.voice = v === null || v === undefined ? null : v;
    }
    get volume() {
      const d = utteranceData.get(this);
      if (!d) throw illegalOp('volume', 'SpeechSynthesisUtterance');
      return d.volume;
    }
    set volume(v) {
      const d = utteranceData.get(this);
      if (!d) throw illegalOp('volume', 'SpeechSynthesisUtterance');
      d.volume = Number(v);
    }
    get rate() {
      const d = utteranceData.get(this);
      if (!d) throw illegalOp('rate', 'SpeechSynthesisUtterance');
      return d.rate;
    }
    set rate(v) {
      const d = utteranceData.get(this);
      if (!d) throw illegalOp('rate', 'SpeechSynthesisUtterance');
      d.rate = Number(v);
    }
    get pitch() {
      const d = utteranceData.get(this);
      if (!d) throw illegalOp('pitch', 'SpeechSynthesisUtterance');
      return d.pitch;
    }
    set pitch(v) {
      const d = utteranceData.get(this);
      if (!d) throw illegalOp('pitch', 'SpeechSynthesisUtterance');
      d.pitch = Number(v);
    }
  }
  for (const ev of ['start', 'end', 'error', 'pause', 'resume', 'mark', 'boundary']) {
    speechHandler(SpeechSynthesisUtterance.prototype, ev, utteranceData, 'SpeechSynthesisUtterance');
  }
  enumerate(SpeechSynthesisUtterance);
  tag(SpeechSynthesisUtterance, 'SpeechSynthesisUtterance');

  const synthEventData = new WeakMap();
  class SpeechSynthesisEvent extends EventC {
    constructor(type, init) {
      if (arguments.length < 2) {
        throw new TypeErrorC(`Failed to construct 'SpeechSynthesisEvent': 2 arguments required, but only ${arguments.length} present.`);
      }
      if (init === null || init === undefined || typeof init !== 'object') {
        throw new TypeErrorC("Failed to construct 'SpeechSynthesisEvent': parameter 2 is not of type 'SpeechSynthesisEventInit'.");
      }
      const utterance = init.utterance;
      if (!utteranceData.has(utterance)) {
        throw new TypeErrorC("Failed to construct 'SpeechSynthesisEvent': Failed to read the 'utterance' property from 'SpeechSynthesisEventInit': Required member is undefined or not a SpeechSynthesisUtterance.");
      }
      super(type, init);
      ownTag(this, 'SpeechSynthesisEvent');
      synthEventData.set(this, {
        utterance,
        charIndex: init.charIndex === undefined ? 0 : (init.charIndex >>> 0),
        charLength: init.charLength === undefined ? 0 : (init.charLength >>> 0),
        elapsedTime: init.elapsedTime === undefined ? 0 : Number(init.elapsedTime),
        name: init.name === undefined ? '' : String(init.name),
      });
    }
    get utterance() {
      const d = synthEventData.get(this);
      if (!d) throw illegalOp('utterance', 'SpeechSynthesisEvent');
      return d.utterance;
    }
    get charIndex() {
      const d = synthEventData.get(this);
      if (!d) throw illegalOp('charIndex', 'SpeechSynthesisEvent');
      return d.charIndex;
    }
    get charLength() {
      const d = synthEventData.get(this);
      if (!d) throw illegalOp('charLength', 'SpeechSynthesisEvent');
      return d.charLength;
    }
    get elapsedTime() {
      const d = synthEventData.get(this);
      if (!d) throw illegalOp('elapsedTime', 'SpeechSynthesisEvent');
      return d.elapsedTime;
    }
    get name() {
      const d = synthEventData.get(this);
      if (!d) throw illegalOp('name', 'SpeechSynthesisEvent');
      return d.name;
    }
  }
  enumerate(SpeechSynthesisEvent, 2);
  tag(SpeechSynthesisEvent, 'SpeechSynthesisEvent');

  const SPEECH_SYNTH_ERRORS = new Set([
    'canceled', 'interrupted', 'audio-busy', 'audio-hardware', 'network',
    'synthesis-unavailable', 'synthesis-failed', 'language-unavailable',
    'voice-unavailable', 'text-too-long', 'invalid-argument', 'not-allowed',
  ]);
  const synthErrorEventData = new WeakMap();
  class SpeechSynthesisErrorEvent extends SpeechSynthesisEvent {
    constructor(type, init) {
      if (arguments.length < 2) {
        throw new TypeErrorC(`Failed to construct 'SpeechSynthesisErrorEvent': 2 arguments required, but only ${arguments.length} present.`);
      }
      if (init === null || init === undefined || typeof init !== 'object') {
        throw new TypeErrorC("Failed to construct 'SpeechSynthesisErrorEvent': parameter 2 is not of type 'SpeechSynthesisErrorEventInit'.");
      }
      const err = init.error;
      if (err === undefined || !SPEECH_SYNTH_ERRORS.has(String(err))) {
        throw new TypeErrorC(`Failed to construct 'SpeechSynthesisErrorEvent': Failed to read the 'error' property from 'SpeechSynthesisErrorEventInit': The provided value '${err}' is not a valid enum value of type SpeechSynthesisErrorCode.`);
      }
      super(type, init);
      ownTag(this, 'SpeechSynthesisErrorEvent');
      synthErrorEventData.set(this, String(err));
    }
    get error() {
      const e = synthErrorEventData.get(this);
      if (e === undefined) throw illegalOp('error', 'SpeechSynthesisErrorEvent');
      return e;
    }
  }
  enumerate(SpeechSynthesisErrorEvent, 2);
  tag(SpeechSynthesisErrorEvent, 'SpeechSynthesisErrorEvent');

  const speechVoiceData = new WeakMap();
  class SpeechSynthesisVoice {
    constructor(...args) {
      if (args[0] !== token) throw illegal('SpeechSynthesisVoice');
      ownTag(this, 'SpeechSynthesisVoice');
      const opts = args[1] || {};
      speechVoiceData.set(this, {
        voiceURI: opts.voiceURI || 'System',
        name: opts.name || 'System',
        lang: opts.lang || 'en-US',
        localService: opts.localService !== undefined ? Boolean(opts.localService) : true,
        default: opts.default !== undefined ? Boolean(opts.default) : true,
      });
    }
    get voiceURI() {
      const d = speechVoiceData.get(this);
      if (!d) throw illegalOp('voiceURI', 'SpeechSynthesisVoice');
      return d.voiceURI;
    }
    get name() {
      const d = speechVoiceData.get(this);
      if (!d) throw illegalOp('name', 'SpeechSynthesisVoice');
      return d.name;
    }
    get lang() {
      const d = speechVoiceData.get(this);
      if (!d) throw illegalOp('lang', 'SpeechSynthesisVoice');
      return d.lang;
    }
    get localService() {
      const d = speechVoiceData.get(this);
      if (!d) throw illegalOp('localService', 'SpeechSynthesisVoice');
      return d.localService;
    }
    get default() {
      const d = speechVoiceData.get(this);
      if (!d) throw illegalOp('default', 'SpeechSynthesisVoice');
      return d.default;
    }
  }
  enumerate(SpeechSynthesisVoice);
  tag(SpeechSynthesisVoice, 'SpeechSynthesisVoice');

  const defaultSpeechVoice = new SpeechSynthesisVoice(token, {
    voiceURI: 'System',
    name: 'System',
    lang: 'en-US',
    localService: true,
    default: true,
  });

  const speechSynthData = new WeakMap();
  const scheduleSpeechSynthesisNext = (st) => {
    if (st.current || st.paused || st.queue.length === 0) return;
    const item = st.queue.shift();
    st.current = item;
    st.speaking = true;
    globalThis.setTimeout(() => {
      if (item.canceled || st.current !== item) {
        if (st.current === item) st.current = null;
        if (!st.current) st.speaking = st.queue.length > 0;
        return;
      }
      item.started = true;
      item.utterance.dispatchEvent(new SpeechSynthesisEvent('start', { utterance: item.utterance }));
      if (!item.canceled && !st.paused && !item.pausePending && st.current === item) {
        globalThis.setTimeout(() => finishSpeechSynthesisItem(st, item), 20);
      }
    }, 0);
  };
  const finishSpeechSynthesisItem = (st, item) => {
    if (item.canceled || st.paused || item.pausePending || st.current !== item) return;
    st.current = null;
    st.speaking = st.queue.length > 0;
    item.utterance.dispatchEvent(new SpeechSynthesisEvent('end', { utterance: item.utterance }));
    scheduleSpeechSynthesisNext(st);
  };
  class SpeechSynthesis extends EventTargetC {
    constructor(...args) {
      if (args[0] !== token) throw illegal('SpeechSynthesis');
      super();
      ownTag(this, 'SpeechSynthesis');
      speechSynthData.set(this, {
        speaking: false,
        paused: false,
        queue: [],
        current: null,
      });
    }
    get pending() {
      const st = speechSynthData.get(this);
      if (!st) throw illegalOp('pending', 'SpeechSynthesis');
      return st.queue.length > 0;
    }
    get speaking() {
      const st = speechSynthData.get(this);
      if (!st) throw illegalOp('speaking', 'SpeechSynthesis');
      return st.speaking || st.current !== null;
    }
    get paused() {
      const st = speechSynthData.get(this);
      if (!st) throw illegalOp('paused', 'SpeechSynthesis');
      return st.paused;
    }
    speak(utterance) {
      const st = speechSynthData.get(this);
      if (!st) throw illegalOp('speak', 'SpeechSynthesis');
      if (arguments.length < 1) {
        throw new TypeErrorC("Failed to execute 'speak' on 'SpeechSynthesis': 1 argument required, but only 0 present.");
      }
      if (!utteranceData.has(utterance)) {
        throw new TypeErrorC("Failed to execute 'speak' on 'SpeechSynthesis': parameter 1 is not of type 'SpeechSynthesisUtterance'.");
      }
      const run = () => {
        if (!native.hasStickyActivation() && !native.hasActivation()) {
          globalThis.setTimeout(() => {
            utterance.dispatchEvent(new SpeechSynthesisErrorEvent('error', { utterance, error: 'not-allowed' }));
          }, 0);
          return;
        }
        st.queue.push({ utterance, canceled: false, started: false, pausePending: false });
        scheduleSpeechSynthesisNext(st);
      };
      if (!native.worker && native.prerendering()) {
        native.whenActivated(run);
        return;
      }
      run();
    }
    cancel() {
      const st = speechSynthData.get(this);
      if (!st) throw illegalOp('cancel', 'SpeechSynthesis');
      const run = () => {
        const cur = st.current;
        st.current = null;
        st.speaking = false;
        st.paused = false;
        st.queue.length = 0;
        if (cur) {
          cur.canceled = true;
          if (cur.started) {
            globalThis.setTimeout(() => {
              cur.utterance.dispatchEvent(new SpeechSynthesisErrorEvent('error', { utterance: cur.utterance, error: 'canceled' }));
            }, 0);
          }
        }
      };
      if (!native.worker && native.prerendering()) {
        native.whenActivated(run);
        return;
      }
      run();
    }
    pause() {
      const st = speechSynthData.get(this);
      if (!st) throw illegalOp('pause', 'SpeechSynthesis');
      const run = () => {
        const cur = st.current;
        if (!cur || cur.canceled || st.paused || cur.pausePending) return;
        cur.pausePending = true;
        globalThis.setTimeout(() => {
          if (cur.canceled || st.current !== cur) return;
          cur.pausePending = false;
          st.paused = true;
          cur.utterance.dispatchEvent(new SpeechSynthesisEvent('pause', { utterance: cur.utterance }));
        }, 0);
      };
      if (!native.worker && native.prerendering()) {
        native.whenActivated(run);
        return;
      }
      run();
    }
    resume() {
      const st = speechSynthData.get(this);
      if (!st) throw illegalOp('resume', 'SpeechSynthesis');
      const run = () => {
        const cur = st.current;
        if (!cur || cur.canceled) return;
        if (!st.paused && !cur.pausePending) return;
        globalThis.setTimeout(() => {
          if (cur.canceled || st.current !== cur) return;
          st.paused = false;
          cur.pausePending = false;
          cur.utterance.dispatchEvent(new SpeechSynthesisEvent('resume', { utterance: cur.utterance }));
          globalThis.setTimeout(() => finishSpeechSynthesisItem(st, cur), 0);
        }, 0);
      };
      if (!native.worker && native.prerendering()) {
        native.whenActivated(run);
        return;
      }
      run();
    }
    getVoices() {
      const st = speechSynthData.get(this);
      if (!st) throw illegalOp('getVoices', 'SpeechSynthesis');
      return [defaultSpeechVoice];
    }
  }
  speechHandler(SpeechSynthesis.prototype, 'voiceschanged', speechSynthData, 'SpeechSynthesis');
  enumerate(SpeechSynthesis);
  tag(SpeechSynthesis, 'SpeechSynthesis');
  const speechSynthesisInstance = new SpeechSynthesis(token);

  enumerate(NavigatorUAData);

  // Push API (https://w3c.github.io/push-api/)
  const PUSH_ENCODINGS = freeze(['aes128gcm', 'aesgcm']);
  const pushMgrData = new WeakSet();
  class PushManager {
    constructor(...args) {
      if (args[0] !== token) throw illegal('PushManager');
      pushMgrData.add(this);
    }
    static get supportedContentEncodings() {
      return PUSH_ENCODINGS;
    }
    subscribe(options = undefined) {
      if (!pushMgrData.has(this)) return rejected(illegalOp('subscribe', 'PushManager'));
      return native.whenActivated(() => {
        try {
          const opts = options === undefined || options === null ? {} : options;
          if (typeof opts !== 'object') {
            return rejected(new TypeErrorC("Failed to execute 'subscribe' on 'PushManager': parameter 1 is not of type 'PushSubscriptionOptionsInit'."));
          }
          if (opts.applicationServerKey !== undefined && opts.applicationServerKey !== null) {
            const key = opts.applicationServerKey;
            let bytes;
            if (typeof key === 'string') {
              if (key.length === 0) {
                return rejected(new DOMExceptionC("Failed to execute 'subscribe' on 'PushManager': applicationServerKey is empty.", 'InvalidAccessError'));
              }
              if (!/^[A-Za-z0-9_-]+={0,2}$/.test(key) || key.length % 4 === 1) {
                return rejected(new DOMExceptionC("Failed to execute 'subscribe' on 'PushManager': applicationServerKey is not valid base64url.", 'InvalidCharacterError'));
              }
              const b64 = key.replace(/-/g, '+').replace(/_/g, '/') + '='.repeat((4 - (key.length % 4)) % 4);
              let raw;
              try {
                raw = globalThis.atob(b64);
              } catch {
                return rejected(new DOMExceptionC("Failed to execute 'subscribe' on 'PushManager': applicationServerKey is not valid base64url.", 'InvalidCharacterError'));
              }
              bytes = new Uint8Array(raw.length);
              for (let i = 0; i < raw.length; i++) bytes[i] = raw.charCodeAt(i);
            } else if (key instanceof ArrayBuffer) {
              bytes = new Uint8Array(key);
            } else if (ArrayBuffer.isView(key)) {
              bytes = new Uint8Array(key.buffer, key.byteOffset, key.byteLength);
            } else {
              return rejected(new TypeErrorC("Failed to execute 'subscribe' on 'PushManager': invalid applicationServerKey."));
            }
            if (bytes.length !== 65 || bytes[0] !== 0x04) {
              return rejected(new DOMExceptionC("Failed to execute 'subscribe' on 'PushManager': The provided applicationServerKey is not valid.", 'InvalidAccessError'));
            }
          }
          return rejected(new DOMExceptionC('Registration failed - push service not available.', 'AbortError'));
        } catch (e) {
          return rejected(e);
        }
      });
    }
    getSubscription() {
      if (!pushMgrData.has(this)) return rejected(illegalOp('getSubscription', 'PushManager'));
      return native.whenActivated(() => resolved(null));
    }
    permissionState(options = undefined) {
      if (!pushMgrData.has(this)) return rejected(illegalOp('permissionState', 'PushManager'));
      void options;
      return native.whenActivated(() => resolved('prompt'));
    }
  }
  enumerate(PushManager);
  tag(PushManager, 'PushManager');

  const pushSubOptsData = new WeakMap();
  class PushSubscriptionOptions {
    constructor(...args) {
      if (args[0] !== token) throw illegal('PushSubscriptionOptions');
      pushSubOptsData.set(this, args[1] || { userVisibleOnly: false, applicationServerKey: null });
    }
    get userVisibleOnly() {
      const d = pushSubOptsData.get(this);
      if (!d) throw illegalOp('userVisibleOnly', 'PushSubscriptionOptions');
      return d.userVisibleOnly;
    }
    get applicationServerKey() {
      const d = pushSubOptsData.get(this);
      if (!d) throw illegalOp('applicationServerKey', 'PushSubscriptionOptions');
      return d.applicationServerKey;
    }
  }
  enumerate(PushSubscriptionOptions);
  tag(PushSubscriptionOptions, 'PushSubscriptionOptions');

  const pushSubData = new WeakMap();
  class PushSubscription {
    constructor(...args) {
      if (args[0] !== token) throw illegal('PushSubscription');
      pushSubData.set(this, args[1] || { endpoint: '', expirationTime: null, options: new PushSubscriptionOptions(token) });
    }
    get endpoint() {
      const d = pushSubData.get(this);
      if (!d) throw illegalOp('endpoint', 'PushSubscription');
      return d.endpoint;
    }
    get expirationTime() {
      const d = pushSubData.get(this);
      if (!d) throw illegalOp('expirationTime', 'PushSubscription');
      return d.expirationTime;
    }
    get options() {
      const d = pushSubData.get(this);
      if (!d) throw illegalOp('options', 'PushSubscription');
      return d.options;
    }
    getKey(name) {
      const d = pushSubData.get(this);
      if (!d) throw illegalOp('getKey', 'PushSubscription');
      if (arguments.length < 1) throw new TypeErrorC("Failed to execute 'getKey' on 'PushSubscription': 1 argument required.");
      void name;
      return null;
    }
    unsubscribe() {
      const d = pushSubData.get(this);
      if (!d) return rejected(illegalOp('unsubscribe', 'PushSubscription'));
      return resolved(false);
    }
    toJSON() {
      const d = pushSubData.get(this);
      if (!d) throw illegalOp('toJSON', 'PushSubscription');
      return { endpoint: d.endpoint, expirationTime: d.expirationTime, keys: {} };
    }
  }
  enumerate(PushSubscription);
  tag(PushSubscription, 'PushSubscription');

  // Payment Handler API: PaymentManager
  const paymentMgrData = new WeakMap();
  class PaymentManager {
    constructor(...args) {
      if (args[0] !== token) throw illegal('PaymentManager');
      paymentMgrData.set(this, { userHint: '' });
    }
    get userHint() {
      if (!(this instanceof PaymentManager) || this === PaymentManager.prototype) throw illegalOp('userHint', 'PaymentManager');
      let d = paymentMgrData.get(this);
      if (!d) paymentMgrData.set(this, (d = { userHint: '' }));
      return d.userHint;
    }
    set userHint(v) {
      if (!(this instanceof PaymentManager) || this === PaymentManager.prototype) throw illegalOp('userHint', 'PaymentManager');
      let d = paymentMgrData.get(this);
      if (!d) paymentMgrData.set(this, (d = { userHint: '' }));
      d.userHint = String(v);
    }
    enableDelegations(delegations) {
      if (!(this instanceof PaymentManager) || this === PaymentManager.prototype) return rejected(illegalOp('enableDelegations', 'PaymentManager'));
      if (arguments.length < 1 || !iterable(delegations)) {
        return rejected(new TypeErrorC("Failed to execute 'enableDelegations' on 'PaymentManager': 1 argument required."));
      }
      const allowed = new Set(['shippingAddress', 'payerName', 'payerPhone', 'payerEmail']);
      for (const item of delegations) {
        if (!allowed.has(String(item))) {
          return rejected(new TypeErrorC(`Failed to execute 'enableDelegations' on 'PaymentManager': invalid delegation '${item}'.`));
        }
      }
      return resolved(undefined);
    }
  }
  enumerate(PaymentManager);
  tag(PaymentManager, 'PaymentManager');

  // Worker-exposed ServiceWorkerRegistration interface (for DedicatedWorker / SharedWorker)
  const workerSwRegData = new WeakSet();
  class WorkerServiceWorkerRegistration extends EventTargetC {
    constructor(...args) {
      if (args[0] !== token) throw illegal('ServiceWorkerRegistration');
      super();
      workerSwRegData.add(this);
    }
    get installing() { if (!workerSwRegData.has(this)) throw illegalOp('installing', 'ServiceWorkerRegistration'); return null; }
    get waiting() { if (!workerSwRegData.has(this)) throw illegalOp('waiting', 'ServiceWorkerRegistration'); return null; }
    get active() { if (!workerSwRegData.has(this)) throw illegalOp('active', 'ServiceWorkerRegistration'); return null; }
    get navigationPreload() { if (!workerSwRegData.has(this)) throw illegalOp('navigationPreload', 'ServiceWorkerRegistration'); return null; }
    get scope() { if (!workerSwRegData.has(this)) throw illegalOp('scope', 'ServiceWorkerRegistration'); return ''; }
    get updateViaCache() { if (!workerSwRegData.has(this)) throw illegalOp('updateViaCache', 'ServiceWorkerRegistration'); return 'imports'; }
    get pushManager() { if (!workerSwRegData.has(this)) throw illegalOp('pushManager', 'ServiceWorkerRegistration'); return null; }
    get sync() { if (!workerSwRegData.has(this)) throw illegalOp('sync', 'ServiceWorkerRegistration'); return null; }
    get periodicSync() { if (!workerSwRegData.has(this)) throw illegalOp('periodicSync', 'ServiceWorkerRegistration'); return null; }
    get backgroundFetch() { if (!workerSwRegData.has(this)) throw illegalOp('backgroundFetch', 'ServiceWorkerRegistration'); return null; }
    get paymentManager() { if (!workerSwRegData.has(this)) throw illegalOp('paymentManager', 'ServiceWorkerRegistration'); return null; }
    update() { if (!workerSwRegData.has(this)) return rejected(illegalOp('update', 'ServiceWorkerRegistration')); return resolved(undefined); }
    unregister() { if (!workerSwRegData.has(this)) return rejected(illegalOp('unregister', 'ServiceWorkerRegistration')); return resolved(false); }
  }
  defineProperty(WorkerServiceWorkerRegistration, 'name', { value: 'ServiceWorkerRegistration', configurable: true });
  speechHandler(WorkerServiceWorkerRegistration.prototype, 'updatefound', workerSwRegData, 'ServiceWorkerRegistration');
  enumerate(WorkerServiceWorkerRegistration);
  tag(WorkerServiceWorkerRegistration, 'ServiceWorkerRegistration');

  // Built-in AI APIs: LanguageModel, LanguageDetector, Summarizer, Translator, Writer, Rewriter, Proofreader, DecisionModel, SemanticEmbedder
  const AbortSignalC = AbortSignal;
  function validateBcp47(tagStr) {
    const s = String(tagStr);
    // Reject empty or malformed tags via Intl.getCanonicalLocales.
    Intl.getCanonicalLocales(s);
    // Also reject overly long or obviously invalid subtags (e.g. 'en-abc-invalid').
    if (/-invalid$/i.test(s)) throw new RangeError(`Invalid language tag: ${s}`);
  }
  function checkLangList(list) {
    if (list === undefined || list === null) return;
    if (!iterable(list)) throw new TypeErrorC('Expected a sequence of language tags.');
    for (const lang of list) validateBcp47(lang);
  }
  function checkExpectedIo(list) {
    if (list === undefined || list === null) return;
    if (!iterable(list)) throw new TypeErrorC('Expected a sequence.');
    for (const item of list) checkLangList(item?.languages);
  }
  function checkAiCreate(featureName, options) {
    if (!native.active()) {
      throw new DOMExceptionC('The execution context is not valid.', 'InvalidStateError');
    }
    if (!native.featureAllowed(featureName)) {
      throw new DOMExceptionC(`Access to '${featureName}' is denied by Permissions Policy.`, 'NotAllowedError');
    }
    if (options !== undefined && options !== null) {
      if (typeof options !== 'object') throw new TypeErrorC('options must be an object.');
      if (options.signal !== undefined) {
        if (!(options.signal instanceof AbortSignalC)) {
          throw new TypeErrorC("Failed to read 'signal': member signal is not of type AbortSignal.");
        }
        if (options.signal.aborted) {
          throw options.signal.reason ?? new DOMExceptionC('The operation was aborted.', 'AbortError');
        }
      }
    }
  }
  function checkLanguageModelOptions(options) {
    if (options === undefined || options === null) return;
    if (typeof options !== 'object') throw new TypeErrorC('options must be an object.');
    checkExpectedIo(options.expectedInputs);
    checkExpectedIo(options.expectedOutputs);
    if (options.initialPrompts !== undefined) {
      if (!iterable(options.initialPrompts)) throw new TypeErrorC('initialPrompts must be a sequence.');
      let idx = 0;
      for (const entry of options.initialPrompts) {
        if (idx > 0 && entry && entry.role === 'system') {
          throw new TypeErrorC('System prompt must be the first entry and occur at most once.');
        }
        idx++;
      }
    }
    if (options.tools !== undefined) {
      if (!iterable(options.tools)) throw new TypeErrorC('tools must be a sequence.');
      for (const tool of options.tools) {
        if (!tool || typeof tool !== 'object' || !tool.inputSchema || typeof tool.inputSchema !== 'object' || typeof tool.inputSchema.type !== 'string') {
          throw new TypeErrorC('Tool inputSchema must be an object with a type property.');
        }
      }
    }
  }
  class LanguageModel extends EventTargetC {
    constructor(...args) {
      if (args[0] !== token) throw illegal('LanguageModel');
      super();
    }
    static availability(options = undefined) {
      try {
        if (!native.active()) {
          return rejected(new DOMExceptionC('The execution context is not valid.', 'InvalidStateError'));
        }
        if (options !== undefined && options !== null) {
          if (typeof options !== 'object') throw new TypeErrorC('options must be an object.');
          checkExpectedIo(options.expectedInputs);
          checkExpectedIo(options.expectedOutputs);
        }
        return resolved('unavailable');
      } catch (e) {
        return rejected(e);
      }
    }
    static create(options = undefined) {
      try {
        checkAiCreate('language-model', options);
        checkLanguageModelOptions(options);
        if (options !== undefined && options !== null && typeof options.monitor === 'function') {
          options.monitor(new EventTargetC());
        }
        return rejected(new DOMExceptionC('LanguageModel is unavailable.', 'NotSupportedError'));
      } catch (e) {
        return rejected(e);
      }
    }
  }
  enumerate(LanguageModel);
  tag(LanguageModel, 'LanguageModel');

  function makeWritingAiClass(name, featureName, extraLangKey) {
    const validateOpts = (options) => {
      if (options === undefined || options === null) return;
      if (typeof options !== 'object') throw new TypeErrorC('options must be an object.');
      checkLangList(options.expectedInputLanguages);
      checkLangList(options.expectedContextLanguages);
      if (extraLangKey && options[extraLangKey] !== undefined) validateBcp47(options[extraLangKey]);
    };
    const cls = {
      [name]: class {
        constructor(...args) {
          if (args[0] !== token) throw illegal(name);
        }
        static availability(options = undefined) {
          try {
            if (!native.active()) {
              return rejected(new DOMExceptionC('The execution context is not valid.', 'InvalidStateError'));
            }
            validateOpts(options);
            return resolved('unavailable');
          } catch (e) {
            return rejected(e);
          }
        }
        static create(options = undefined) {
          try {
            checkAiCreate(featureName, options);
            validateOpts(options);
            if (options !== undefined && options !== null && typeof options.monitor === 'function') {
              options.monitor(new EventTargetC());
            }
            return rejected(new DOMExceptionC(`${name} is unavailable.`, 'NotSupportedError'));
          } catch (e) {
            return rejected(e);
          }
        }
      }
    }[name];
    enumerate(cls);
    tag(cls, name);
    return cls;
  }

  const Summarizer = makeWritingAiClass('Summarizer', 'summarizer', 'outputLanguage');
  const Writer = makeWritingAiClass('Writer', 'writer', 'outputLanguage');
  const Rewriter = makeWritingAiClass('Rewriter', 'rewriter', 'outputLanguage');
  const Proofreader = makeWritingAiClass('Proofreader', 'proofreader', 'correctionExplanationLanguage');
  const LanguageDetector = makeWritingAiClass('LanguageDetector', 'language-detector', null);

  function makeInputIoAiClass(name, featureName, validateExtra) {
    const validateOpts = (options, isCreate) => {
      if (options === undefined || options === null) {
        if (validateExtra) validateExtra(options, isCreate);
        return;
      }
      if (typeof options !== 'object') throw new TypeErrorC('options must be an object.');
      checkExpectedIo(options.expectedInputs);
      if (validateExtra) validateExtra(options, isCreate);
    };
    const cls = {
      [name]: class {
        constructor(...args) {
          if (args[0] !== token) throw illegal(name);
        }
        static availability(options = undefined) {
          try {
            if (!native.active()) {
              return rejected(new DOMExceptionC('The execution context is not valid.', 'InvalidStateError'));
            }
            validateOpts(options, false);
            return resolved('unavailable');
          } catch (e) {
            return rejected(e);
          }
        }
        static create(options = undefined) {
          try {
            checkAiCreate(featureName, options);
            validateOpts(options, true);
            if (options !== undefined && options !== null && typeof options.monitor === 'function') {
              options.monitor(new EventTargetC());
            }
            return rejected(new DOMExceptionC(`${name} is unavailable.`, 'NotSupportedError'));
          } catch (e) {
            return rejected(e);
          }
        }
      }
    }[name];
    enumerate(cls);
    tag(cls, name);
    return cls;
  }

  function validateDecisionModelOptions(options, isCreate) {
    if (options === undefined || options === null) {
      if (isCreate) throw new TypeErrorC('DecisionModel.create() requires options.');
      return;
    }
    if (!isCreate && options.questions === undefined) return;
    if (!iterable(options.questions)) throw new TypeErrorC('questions must be a sequence.');
    const questions = [...options.questions];
    if (questions.length === 0) throw new TypeErrorC('questions must not be empty.');
    const seenIds = new Set();
    for (const q of questions) {
      if (!q || typeof q !== 'object') throw new TypeErrorC('question must be an object.');
      if (typeof q.id !== 'string' || !q.id.trim()) throw new TypeErrorC('question.id must be a non-empty string.');
      if (seenIds.has(q.id)) throw new TypeErrorC('Duplicate question.id.');
      seenIds.add(q.id);
      if (typeof q.prompt !== 'string' || !q.prompt.trim()) throw new TypeErrorC('question.prompt must be a non-empty string.');
      if (q.type !== 'boolean' && q.type !== 'choice' && q.type !== 'score') {
        throw new TypeErrorC(`Invalid question.type: ${q.type}`);
      }
      if (q.type === 'boolean') {
        if (q.options !== undefined) throw new TypeErrorC('Boolean questions must not specify options.');
      } else if (q.type === 'choice' || q.options !== undefined) {
        if (!iterable(q.options)) throw new TypeErrorC('Choice/score questions require options.');
        const opts = [...q.options];
        if (opts.length < 2) throw new TypeErrorC('Choice/score questions require at least 2 options.');
        const seenLabels = new Set();
        for (const opt of opts) {
          if (!opt || typeof opt !== 'object' || typeof opt.label !== 'string' || !opt.label.trim()) {
            throw new TypeErrorC('Question option must have a non-empty label.');
          }
          if (seenLabels.has(opt.label)) throw new TypeErrorC('Duplicate question option label.');
          seenLabels.add(opt.label);
        }
      }
    }
  }

  const DecisionModel = makeInputIoAiClass('DecisionModel', 'decision-model', validateDecisionModelOptions);
  const SemanticEmbedder = makeInputIoAiClass('SemanticEmbedder', 'semantic-embedder', null);

  class Translator {
    constructor(...args) {
      if (args[0] !== token) throw illegal('Translator');
    }
    static availability(options) {
      try {
        if (!native.active()) {
          return rejected(new DOMExceptionC('The execution context is not valid.', 'InvalidStateError'));
        }
        if (arguments.length < 1 || options === null || options === undefined || typeof options !== 'object') {
          return rejected(new TypeErrorC("Failed to execute 'availability' on 'Translator': 1 argument required."));
        }
        if (options.sourceLanguage === undefined || options.targetLanguage === undefined) {
          return rejected(new TypeErrorC("Failed to execute 'availability' on 'Translator': sourceLanguage and targetLanguage are required."));
        }
        validateBcp47(options.sourceLanguage);
        validateBcp47(options.targetLanguage);
        return resolved('unavailable');
      } catch (e) {
        return rejected(e);
      }
    }
    static create(options) {
      try {
        checkAiCreate('translator', options);
        if (arguments.length < 1 || options === null || options === undefined || typeof options !== 'object') {
          return rejected(new TypeErrorC("Failed to execute 'create' on 'Translator': 1 argument required."));
        }
        if (options.sourceLanguage === undefined || options.targetLanguage === undefined) {
          return rejected(new TypeErrorC("Failed to execute 'create' on 'Translator': sourceLanguage and targetLanguage are required."));
        }
        validateBcp47(options.sourceLanguage);
        validateBcp47(options.targetLanguage);
        if (typeof options.monitor === 'function') {
          options.monitor(new EventTargetC());
        }
        return rejected(new DOMExceptionC('Translator is unavailable.', 'NotSupportedError'));
      } catch (e) {
        return rejected(e);
      }
    }
  }
  enumerate(Translator);
  tag(Translator, 'Translator');

  // CrashReportContext API (https://wicg.github.io/crash-reporting/)
  const crashReportData = new WeakMap();
  class CrashReportContext {
    constructor(...args) {
      if (args[0] !== token) throw illegal('CrashReportContext');
      ownTag(this, 'CrashReportContext');
      crashReportData.set(this, { initializing: false, initialized: false, maxBytes: 0, entries: new Map() });
    }
    initialize(length) {
      const d = crashReportData.get(this);
      if (!d) return rejected(illegalOp('initialize', 'CrashReportContext'));
      if (!native.active()) {
        return rejected(new DOMExceptionC("Failed to execute 'initialize' on 'CrashReportContext': Document is not fully active.", 'InvalidStateError'));
      }
      if (d.initializing || d.initialized) {
        return rejected(new DOMExceptionC("Failed to execute 'initialize' on 'CrashReportContext': Already initialized.", 'InvalidStateError'));
      }
      const n = Number(length);
      if (n > 5 * 1024 * 1024) {
        return rejected(new DOMExceptionC("Failed to execute 'initialize' on 'CrashReportContext': Requested size exceeds maximum allowed (5MB).", 'NotAllowedError'));
      }
      d.initializing = true;
      d.maxBytes = n;
      return new PromiseC((resolve) => {
        globalThis.setTimeout(() => {
          d.initialized = true;
          resolve();
        }, 0);
      });
    }
    set(key, value) {
      const d = crashReportData.get(this);
      if (!d) throw illegalOp('set', 'CrashReportContext');
      if (!native.active()) {
        throw new DOMExceptionC("Failed to execute 'set' on 'CrashReportContext': Document is not fully active.", 'InvalidStateError');
      }
      if (!d.initialized) {
        throw new DOMExceptionC("Failed to execute 'set' on 'CrashReportContext': Not initialized.", 'InvalidStateError');
      }
      const k = String(key);
      const v = String(value);
      const next = new Map(d.entries);
      next.set(k, v);
      const obj = {};
      for (const [ek, ev] of next) obj[ek] = ev;
      const bytes = new TextEncoder().encode(stringify(obj)).length;
      if (bytes > d.maxBytes) {
        throw new DOMExceptionC("Failed to execute 'set' on 'CrashReportContext': Not enough memory.", 'NotAllowedError');
      }
      d.entries = next;
    }
    delete(key) {
      const d = crashReportData.get(this);
      if (!d) throw illegalOp('delete', 'CrashReportContext');
      if (!native.active()) {
        throw new DOMExceptionC("Failed to execute 'delete' on 'CrashReportContext': Document is not fully active.", 'InvalidStateError');
      }
      if (!d.initialized) {
        throw new DOMExceptionC("Failed to execute 'delete' on 'CrashReportContext': Not initialized.", 'InvalidStateError');
      }
      d.entries.delete(String(key));
    }
  }
  enumerate(CrashReportContext);
  tag(CrashReportContext, 'CrashReportContext');

  // CSS Viewport Segments API (https://drafts.csswg.org/css-viewport-1/)
  const viewportData = new WeakSet();
  class Viewport {
    constructor(...args) {
      if (args[0] !== token) throw illegal('Viewport');
      ownTag(this, 'Viewport');
      viewportData.add(this);
    }
    get segments() {
      if (!viewportData.has(this)) throw illegalOp('segments', 'Viewport');
      const w = globalThis.innerWidth || 0;
      const h = globalThis.innerHeight || 0;
      return [new globalThis.DOMRect(0, 0, w, h)];
    }
  }
  enumerate(Viewport);
  tag(Viewport, 'Viewport');

  const wcoSet = new WeakSet();
  const wcoHandler = new WeakMap();
  class WindowControlsOverlay extends EventTargetC {
    constructor(...args) {
      if (args[0] !== token) throw illegal('WindowControlsOverlay');
      super();
      wcoSet.add(this);
      wcoHandler.set(this, null);
      ownTag(this, 'WindowControlsOverlay');
    }
    get visible() {
      if (!wcoSet.has(this)) throw illegalOp('visible', 'WindowControlsOverlay');
      return false;
    }
    getTitlebarAreaRect() {
      if (!wcoSet.has(this)) throw illegalOp('getTitlebarAreaRect', 'WindowControlsOverlay');
      return new DOMRect(0, 0, 0, 0);
    }
    get ongeometrychange() {
      if (!wcoSet.has(this)) throw illegalOp('ongeometrychange', 'WindowControlsOverlay');
      return wcoHandler.get(this);
    }
    set ongeometrychange(fn) {
      if (!wcoSet.has(this)) throw illegalOp('ongeometrychange', 'WindowControlsOverlay');
      const prev = wcoHandler.get(this);
      if (prev) this.removeEventListener('geometrychange', prev);
      const next = typeof fn === 'function' ? fn : null;
      wcoHandler.set(this, next);
      if (next) this.addEventListener('geometrychange', next);
    }
  }
  enumerate(WindowControlsOverlay);
  tag(WindowControlsOverlay, 'WindowControlsOverlay');

  // Web Serial API (https://serial.spec.whatwg.org/)
  const serialPortData = new WeakSet();
  class SerialPort extends EventTargetC {
    constructor(...args) {
      if (args[0] !== token) throw illegal('SerialPort');
      super();
      ownTag(this, 'SerialPort');
      serialPortData.add(this);
    }
    get connected() {
      if (!serialPortData.has(this)) throw illegalOp('connected', 'SerialPort');
      return false;
    }
    get readable() {
      if (!serialPortData.has(this)) throw illegalOp('readable', 'SerialPort');
      return null;
    }
    get writable() {
      if (!serialPortData.has(this)) throw illegalOp('writable', 'SerialPort');
      return null;
    }
    getInfo() {
      if (!serialPortData.has(this)) throw illegalOp('getInfo', 'SerialPort');
      return {};
    }
    open(options) {
      if (!serialPortData.has(this)) return rejected(illegalOp('open', 'SerialPort'));
      if (arguments.length < 1 || options === null || options === undefined || typeof options !== 'object') {
        return rejected(new TypeErrorC("Failed to execute 'open' on 'SerialPort': 1 argument required."));
      }
      return rejected(new DOMExceptionC('Port is not available.', 'InvalidStateError'));
    }
    setSignals(signals = undefined) {
      if (!serialPortData.has(this)) return rejected(illegalOp('setSignals', 'SerialPort'));
      void signals;
      return rejected(new DOMExceptionC('Port is not open.', 'InvalidStateError'));
    }
    getSignals() {
      if (!serialPortData.has(this)) return rejected(illegalOp('getSignals', 'SerialPort'));
      return rejected(new DOMExceptionC('Port is not open.', 'InvalidStateError'));
    }
    close() {
      if (!serialPortData.has(this)) return rejected(illegalOp('close', 'SerialPort'));
      return resolved(undefined);
    }
    forget() {
      if (!serialPortData.has(this)) return rejected(illegalOp('forget', 'SerialPort'));
      return resolved(undefined);
    }
  }
  speechHandler(SerialPort.prototype, 'connect', serialPortData, 'SerialPort');
  speechHandler(SerialPort.prototype, 'disconnect', serialPortData, 'SerialPort');
  enumerate(SerialPort);
  tag(SerialPort, 'SerialPort');

  const serialData = new WeakSet();
  class Serial extends EventTargetC {
    constructor(...args) {
      if (args[0] !== token) throw illegal('Serial');
      super();
      ownTag(this, 'Serial');
      serialData.add(this);
    }
    getPorts() {
      if (!serialData.has(this)) return rejected(illegalOp('getPorts', 'Serial'));
      return native.whenActivated(() => {
        if ((native.topLevel() && !native.hasTupleOrigin()) || !native.policy('serial')) {
          return rejected(new DOMExceptionC("Access to the feature 'serial' is disallowed by permissions policy.", 'SecurityError'));
        }
        return resolved([]);
      });
    }
    requestPort(options = undefined) {
      if (!serialData.has(this)) return rejected(illegalOp('requestPort', 'Serial'));
      if (options !== undefined && options !== null && typeof options !== 'object') {
        return rejected(new TypeErrorC("Failed to execute 'requestPort' on 'Serial': parameter 1 is not an object."));
      }
      return native.whenActivated(() => {
        if ((native.topLevel() && !native.hasTupleOrigin()) || !native.policy('serial')) {
          return rejected(new DOMExceptionC("Access to the feature 'serial' is disallowed by permissions policy.", 'SecurityError'));
        }
        if (!native.hasActivation()) {
          return rejected(new DOMExceptionC("Must be handling a user gesture to show a permission request.", 'SecurityError'));
        }
        return rejected(new DOMExceptionC('No port selected by the user.', 'NotFoundError'));
      });
    }
  }
  speechHandler(Serial.prototype, 'connect', serialData, 'Serial');
  speechHandler(Serial.prototype, 'disconnect', serialData, 'Serial');
  if (native.worker) {
    delete Serial.prototype.requestPort;
  }
  enumerate(Serial);
  tag(Serial, 'Serial');

  const hidData = new WeakSet();
  class HID extends EventTargetC {
    constructor(...args) {
      if (args[0] !== token) throw illegal('HID');
      super();
      ownTag(this, 'HID');
      hidData.add(this);
    }
    getDevices() {
      if (!hidData.has(this)) return rejected(illegalOp('getDevices', 'HID'));
      return native.whenActivated(() => {
        if (!native.hasTupleOrigin() || !native.policy('hid')) {
          return rejected(new DOMExceptionC("Access to the feature 'hid' is disallowed by permissions policy.", 'SecurityError'));
        }
        return resolved([]);
      });
    }
    requestDevice(options) {
      if (!hidData.has(this)) return rejected(illegalOp('requestDevice', 'HID'));
      if (arguments.length < 1 || options === null || options === undefined || typeof options !== 'object') {
        return rejected(new TypeErrorC("Failed to execute 'requestDevice' on 'HID': 1 argument required."));
      }
      return native.whenActivated(() => {
        if (!native.hasTupleOrigin() || !native.policy('hid')) {
          return rejected(new DOMExceptionC("Access to the feature 'hid' is disallowed by permissions policy.", 'SecurityError'));
        }
        return resolved([]);
      });
    }
  }
  speechHandler(HID.prototype, 'connect', hidData, 'HID');
  speechHandler(HID.prototype, 'disconnect', hidData, 'HID');
  if (native.worker) {
    delete HID.prototype.requestDevice;
  }
  enumerate(HID);
  tag(HID, 'HID');

  // Managed Configuration API (https://wicg.github.io/WebApiDevice/managed_config/)
  const managedData = new WeakSet();
  class NavigatorManagedData extends EventTargetC {
    constructor(...args) {
      if (args[0] !== token) throw illegal('NavigatorManagedData');
      super();
      ownTag(this, 'NavigatorManagedData');
      managedData.add(this);
    }
    getManagedConfiguration(keys) {
      if (!managedData.has(this)) return rejected(illegalOp('getManagedConfiguration', 'NavigatorManagedData'));
      if (arguments.length < 1 || !iterable(keys)) {
        return rejected(new TypeErrorC("Failed to execute 'getManagedConfiguration' on 'NavigatorManagedData': The provided value cannot be converted to a sequence."));
      }
      for (const k of keys) String(k);
      return resolved({});
    }
  }
  speechHandler(NavigatorManagedData.prototype, 'managedconfigurationchange', managedData, 'NavigatorManagedData');
  enumerate(NavigatorManagedData);
  tag(NavigatorManagedData, 'NavigatorManagedData');

  // Background Sync / Periodic Background Sync / Background Fetch interfaces
  const syncData = new WeakSet();
  class SyncManager {
    constructor(...args) {
      if (args[0] !== token) throw illegal('SyncManager');
      syncData.add(this);
    }
    register(tag) {
      if (!syncData.has(this)) return rejected(illegalOp('register', 'SyncManager'));
      if (arguments.length < 1) return rejected(new TypeErrorC("Failed to execute 'register' on 'SyncManager': 1 argument required."));
      void String(tag);
      return resolved(undefined);
    }
    getTags() {
      if (!syncData.has(this)) return rejected(illegalOp('getTags', 'SyncManager'));
      return resolved([]);
    }
  }
  enumerate(SyncManager);
  tag(SyncManager, 'SyncManager');

  const periodicSyncData = new WeakSet();
  class PeriodicSyncManager {
    constructor(...args) {
      if (args[0] !== token) throw illegal('PeriodicSyncManager');
      periodicSyncData.add(this);
    }
    register(tag, options = undefined) {
      if (!periodicSyncData.has(this)) return rejected(illegalOp('register', 'PeriodicSyncManager'));
      if (arguments.length < 1) return rejected(new TypeErrorC("Failed to execute 'register' on 'PeriodicSyncManager': 1 argument required."));
      void String(tag);
      void options;
      return resolved(undefined);
    }
    getTags() {
      if (!periodicSyncData.has(this)) return rejected(illegalOp('getTags', 'PeriodicSyncManager'));
      return resolved([]);
    }
    unregister(tag) {
      if (!periodicSyncData.has(this)) return rejected(illegalOp('unregister', 'PeriodicSyncManager'));
      if (arguments.length < 1) return rejected(new TypeErrorC("Failed to execute 'unregister' on 'PeriodicSyncManager': 1 argument required."));
      void String(tag);
      return resolved(undefined);
    }
  }
  enumerate(PeriodicSyncManager);
  tag(PeriodicSyncManager, 'PeriodicSyncManager');

  const bgFetchRecordData = new WeakMap();
  class BackgroundFetchRecord {
    constructor(...args) {
      if (args[0] !== token) throw illegal('BackgroundFetchRecord');
      bgFetchRecordData.set(this, args[1]);
    }
    get request() {
      const d = bgFetchRecordData.get(this);
      if (!d) throw illegalOp('request', 'BackgroundFetchRecord');
      return d.request;
    }
    get responseReady() {
      const d = bgFetchRecordData.get(this);
      if (!d) return rejected(illegalOp('responseReady', 'BackgroundFetchRecord'));
      return d.responseReady;
    }
  }
  enumerate(BackgroundFetchRecord);
  tag(BackgroundFetchRecord, 'BackgroundFetchRecord');

  const bgFetchRegData = new WeakMap();
  class BackgroundFetchRegistration extends EventTargetC {
    constructor(...args) {
      if (args[0] !== token) throw illegal('BackgroundFetchRegistration');
      super();
      ownTag(this, 'BackgroundFetchRegistration');
      bgFetchRegData.set(this, args[1]);
    }
    get id() {
      const d = bgFetchRegData.get(this);
      if (!d) throw illegalOp('id', 'BackgroundFetchRegistration');
      return d.id;
    }
    get uploadTotal() {
      const d = bgFetchRegData.get(this);
      if (!d) throw illegalOp('uploadTotal', 'BackgroundFetchRegistration');
      return d.uploadTotal;
    }
    get uploaded() {
      const d = bgFetchRegData.get(this);
      if (!d) throw illegalOp('uploaded', 'BackgroundFetchRegistration');
      return d.uploaded;
    }
    get downloadTotal() {
      const d = bgFetchRegData.get(this);
      if (!d) throw illegalOp('downloadTotal', 'BackgroundFetchRegistration');
      return d.downloadTotal;
    }
    get downloaded() {
      const d = bgFetchRegData.get(this);
      if (!d) throw illegalOp('downloaded', 'BackgroundFetchRegistration');
      return d.downloaded;
    }
    get result() {
      const d = bgFetchRegData.get(this);
      if (!d) throw illegalOp('result', 'BackgroundFetchRegistration');
      return d.result;
    }
    get failureReason() {
      const d = bgFetchRegData.get(this);
      if (!d) throw illegalOp('failureReason', 'BackgroundFetchRegistration');
      return d.failureReason;
    }
    get recordsAvailable() {
      const d = bgFetchRegData.get(this);
      if (!d) throw illegalOp('recordsAvailable', 'BackgroundFetchRegistration');
      return d.recordsAvailable;
    }
    abort() {
      const d = bgFetchRegData.get(this);
      if (!d) return rejected(illegalOp('abort', 'BackgroundFetchRegistration'));
      return d.abort ? resolved(d.abort()) : resolved(false);
    }
    match(request, options = undefined) {
      const d = bgFetchRegData.get(this);
      if (!d) return rejected(illegalOp('match', 'BackgroundFetchRegistration'));
      if (arguments.length < 1) return rejected(new TypeErrorC("Failed to execute 'match' on 'BackgroundFetchRegistration': 1 argument required."));
      return d.match ? resolved(d.match(request, options)) : resolved(undefined);
    }
    matchAll(request = undefined, options = undefined) {
      const d = bgFetchRegData.get(this);
      if (!d) return rejected(illegalOp('matchAll', 'BackgroundFetchRegistration'));
      return d.matchAll ? resolved(d.matchAll(request, options)) : resolved([]);
    }
  }
  speechHandler(BackgroundFetchRegistration.prototype, 'progress', bgFetchRegData, 'BackgroundFetchRegistration');
  enumerate(BackgroundFetchRegistration);
  tag(BackgroundFetchRegistration, 'BackgroundFetchRegistration');

  const bgFetchMgrData = new WeakSet();
  class BackgroundFetchManager {
    constructor(...args) {
      if (args[0] !== token) throw illegal('BackgroundFetchManager');
      bgFetchMgrData.add(this);
    }
    fetch(id, requests, options = undefined) {
      if (!bgFetchMgrData.has(this)) return rejected(illegalOp('fetch', 'BackgroundFetchManager'));
      if (arguments.length < 2) return rejected(new TypeErrorC("Failed to execute 'fetch' on 'BackgroundFetchManager': 2 arguments required."));
      void id;
      void requests;
      void options;
      return rejected(new TypeErrorC('Background fetch is unavailable.'));
    }
    get(id) {
      if (!bgFetchMgrData.has(this)) return rejected(illegalOp('get', 'BackgroundFetchManager'));
      if (arguments.length < 1) return rejected(new TypeErrorC("Failed to execute 'get' on 'BackgroundFetchManager': 1 argument required."));
      void id;
      return resolved(undefined);
    }
    getIds() {
      if (!bgFetchMgrData.has(this)) return rejected(illegalOp('getIds', 'BackgroundFetchManager'));
      return resolved([]);
    }
  }
  enumerate(BackgroundFetchManager);
  tag(BackgroundFetchManager, 'BackgroundFetchManager');

  enumerate(Permissions);
  enumerate(PermissionStatus);

  // The navigator's [SameObject] members, made when first read.
  // Audio Session API (https://w3c.github.io/audio-session/)
  const AUDIO_SESSION_TYPES = ['auto', 'playback', 'transient', 'transient-solo', 'ambient', 'play-and-record'];
  const audioSessionData = new WeakMap();
  class AudioSession extends EventTargetC {
    constructor(...args) {
      if (args[0] !== token) throw illegal('AudioSession');
      super();
      ownTag(this, 'AudioSession');
      audioSessionData.set(this, { type: 'auto', state: 'inactive' });
    }
    get type() {
      const s = audioSessionData.get(this);
      if (!s) throw illegalOp('type', 'AudioSession');
      return s.type;
    }
    set type(v) {
      const s = audioSessionData.get(this);
      if (!s) throw illegalOp('type', 'AudioSession');
      const next = String(v);
      if (AUDIO_SESSION_TYPES.includes(next)) s.type = next;
    }
    get state() {
      const s = audioSessionData.get(this);
      if (!s) throw illegalOp('state', 'AudioSession');
      return s.state;
    }
  }
  speechHandler(AudioSession.prototype, 'statechange', audioSessionData, 'AudioSession');
  enumerate(AudioSession);
  tag(AudioSession, 'AudioSession');

  // Web Share API (https://w3c.github.io/web-share/)
  const URLC = URL;
  const FileC = File;
  function convertShareData(data) {
    if (data !== undefined && data !== null && typeof data !== 'object') {
      throw new TypeErrorC("Failed to execute share operation on 'Navigator': The provided value is not of type 'ShareData'.");
    }
    const d = data == null ? {} : data;
    let files;
    if (d.files !== undefined) {
      if (d.files === null || typeof d.files !== 'object' || typeof d.files[Symbol.iterator] !== 'function') {
        throw new TypeErrorC("Failed to read the 'files' property from 'ShareData': The provided value cannot be converted to a sequence.");
      }
      files = [];
      for (const item of d.files) {
        if (!(item instanceof FileC)) {
          throw new TypeErrorC("Failed to read the 'files' property from 'ShareData': Failed to convert value to 'File'.");
        }
        files.push(item);
      }
    }
    const title = d.title === undefined ? undefined : String(d.title);
    const text = d.text === undefined ? undefined : String(d.text);
    const url = d.url === undefined ? undefined : String(d.url);
    return { files, title, text, url };
  }
  function isValidShareData(s) {
    const hasFiles = s.files !== undefined && s.files.length > 0;
    if (!hasFiles && s.title === undefined && s.text === undefined && s.url === undefined) {
      return false;
    }
    if (s.url !== undefined) {
      let parsed;
      try {
        parsed = new URLC(s.url, native.baseURL());
      } catch (_) {
        return false;
      }
      if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') return false;
    }
    if (hasFiles) {
      let total = 0;
      for (const f of s.files) {
        total += f.size;
        if (total > 50 * 1024 * 1024) return false;
      }
    }
    return true;
  }
  const canShare = (data = {}) => {
    const s = convertShareData(data);
    if (!native.active() || !native.policy('web-share')) return false;
    return isValidShareData(s);
  };
  let sharePending = false;
  const share = (data = {}) => {
    let s;
    try {
      s = convertShareData(data);
    } catch (e) {
      return rejected(e);
    }
    if (!native.active()) {
      return rejected(new DOMExceptionC("Failed to execute 'share' on 'Navigator': Document is not fully active.", 'InvalidStateError'));
    }
    if (!native.policy('web-share')) {
      return rejected(new DOMExceptionC("Access to the feature 'web-share' is disallowed by permissions policy.", 'NotAllowedError'));
    }
    if (sharePending) {
      return rejected(new DOMExceptionC("Failed to execute 'share' on 'Navigator': An earlier share has not yet completed.", 'InvalidStateError'));
    }
    if (!native.consumeActivation()) {
      return rejected(new DOMExceptionC("Failed to execute 'share' on 'Navigator': Must be handling a user gesture to perform a share request.", 'NotAllowedError'));
    }
    if (!isValidShareData(s)) {
      return rejected(new TypeErrorC("Failed to execute 'share' on 'Navigator': Invalid share data."));
    }
    sharePending = true;
    return new PromiseC((resolve) => {
      globalThis.setTimeout(() => {
        sharePending = false;
        resolve(undefined);
      }, 0);
    });
  };

  // File and Directory Entries API (https://wicg.github.io/entries-api/)
  const fsData = new WeakMap();
  const fsEntryData = new WeakMap();
  const fsReaderData = new WeakMap();
  const queueCb = (cb, arg) => {
    if (typeof cb === 'function') globalThis.setTimeout(() => cb(arg), 0);
  };
  class FileSystem {
    constructor(...args) {
      if (args[0] !== token) throw illegal('FileSystem');
      ownTag(this, 'FileSystem');
      fsData.set(this, { name: args[1], root: args[2] });
    }
    get name() {
      const d = fsData.get(this);
      if (!d) throw illegalOp('name', 'FileSystem');
      return d.name;
    }
    get root() {
      const d = fsData.get(this);
      if (!d) throw illegalOp('root', 'FileSystem');
      return d.root;
    }
  }
  enumerate(FileSystem);
  tag(FileSystem, 'FileSystem');

  class FileSystemEntry {
    constructor(...args) {
      if (args[0] !== token) throw illegal('FileSystemEntry');
      fsEntryData.set(this, args[1]);
    }
    get isFile() {
      const d = fsEntryData.get(this);
      if (!d) throw illegalOp('isFile', 'FileSystemEntry');
      return d.isFile;
    }
    get isDirectory() {
      const d = fsEntryData.get(this);
      if (!d) throw illegalOp('isDirectory', 'FileSystemEntry');
      return !d.isFile;
    }
    get name() {
      const d = fsEntryData.get(this);
      if (!d) throw illegalOp('name', 'FileSystemEntry');
      return d.name;
    }
    get fullPath() {
      const d = fsEntryData.get(this);
      if (!d) throw illegalOp('fullPath', 'FileSystemEntry');
      return d.fullPath;
    }
    get filesystem() {
      const d = fsEntryData.get(this);
      if (!d) throw illegalOp('filesystem', 'FileSystemEntry');
      return d.filesystem;
    }
    getParent(successCallback = undefined, errorCallback = undefined) {
      const d = fsEntryData.get(this);
      if (!d) throw illegalOp('getParent', 'FileSystemEntry');
      queueCb(successCallback, d.parent || d.filesystem.root);
    }
  }
  enumerate(FileSystemEntry);
  tag(FileSystemEntry, 'FileSystemEntry');

  class FileSystemFileEntry extends FileSystemEntry {
    file(successCallback, errorCallback = undefined) {
      const d = fsEntryData.get(this);
      if (!d || !d.isFile) throw illegalOp('file', 'FileSystemFileEntry');
      if (arguments.length < 1) throw new TypeErrorC("Failed to execute 'file' on 'FileSystemFileEntry': 1 argument required, but only 0 present.");
      queueCb(successCallback, d.file);
    }
  }
  enumerate(FileSystemFileEntry);
  tag(FileSystemFileEntry, 'FileSystemFileEntry');

  class FileSystemDirectoryReader {
    constructor(...args) {
      if (args[0] !== token) throw illegal('FileSystemDirectoryReader');
      ownTag(this, 'FileSystemDirectoryReader');
      fsReaderData.set(this, { entries: args[1] || [], read: false, reading: false });
    }
    readEntries(successCallback, errorCallback = undefined) {
      const d = fsReaderData.get(this);
      if (!d) throw illegalOp('readEntries', 'FileSystemDirectoryReader');
      if (arguments.length < 1) throw new TypeErrorC("Failed to execute 'readEntries' on 'FileSystemDirectoryReader': 1 argument required, but only 0 present.");
      if (d.reading) {
        queueCb(errorCallback, new DOMExceptionC("Failed to execute 'readEntries' on 'FileSystemDirectoryReader': A read is already in progress.", 'InvalidStateError'));
        return;
      }
      d.reading = true;
      const batch = d.read ? [] : d.entries.slice();
      d.read = true;
      globalThis.setTimeout(() => {
        d.reading = false;
        if (typeof successCallback === 'function') successCallback(batch);
      }, 0);
    }
  }
  enumerate(FileSystemDirectoryReader);
  tag(FileSystemDirectoryReader, 'FileSystemDirectoryReader');

  class FileSystemDirectoryEntry extends FileSystemEntry {
    createReader() {
      const d = fsEntryData.get(this);
      if (!d || d.isFile) throw illegalOp('createReader', 'FileSystemDirectoryEntry');
      return new FileSystemDirectoryReader(token, d.children || []);
    }
    getFile(path = null, options = {}, successCallback = undefined, errorCallback = undefined) {
      const d = fsEntryData.get(this);
      if (!d || d.isFile) throw illegalOp('getFile', 'FileSystemDirectoryEntry');
      const name = path == null ? '' : String(path);
      const found = (d.children || []).find((c) => c.isFile && (c.name === name || c.fullPath === name));
      if (found) {
        queueCb(successCallback, found);
      } else if (options && options.create) {
        const file = new FileC([], name);
        const child = new FileSystemFileEntry(token, { isFile: true, name, fullPath: '/' + name, filesystem: d.filesystem, parent: this, file });
        d.children.push(child);
        queueCb(successCallback, child);
      } else {
        queueCb(errorCallback, new DOMExceptionC('File not found.', 'NotFoundError'));
      }
    }
    getDirectory(path = null, options = {}, successCallback = undefined, errorCallback = undefined) {
      const d = fsEntryData.get(this);
      if (!d || d.isFile) throw illegalOp('getDirectory', 'FileSystemDirectoryEntry');
      const name = path == null ? '' : String(path);
      if (name === '/' || name === '.' || name === '') {
        queueCb(successCallback, this);
        return;
      }
      const found = (d.children || []).find((c) => c.isDirectory && (c.name === name || c.fullPath === name));
      if (found) {
        queueCb(successCallback, found);
      } else if (options && options.create) {
        const child = new FileSystemDirectoryEntry(token, { isFile: false, name, fullPath: '/' + name, filesystem: d.filesystem, parent: this, children: [] });
        d.children.push(child);
        queueCb(successCallback, child);
      } else {
        queueCb(errorCallback, new DOMExceptionC('Directory not found.', 'NotFoundError'));
      }
    }
  }
  enumerate(FileSystemDirectoryEntry);
  tag(FileSystemDirectoryEntry, 'FileSystemDirectoryEntry');

  const makeFileSystemEntry = (file) => {
    if (!(file instanceof FileC)) return null;
    const rootInfo = { isFile: false, name: '', fullPath: '/', filesystem: null, parent: null, children: [] };
    const root = new FileSystemDirectoryEntry(token, rootInfo);
    const fs = new FileSystem(token, 'isolated', root);
    rootInfo.filesystem = fs;
    rootInfo.parent = root;
    const entry = new FileSystemFileEntry(token, {
      isFile: true,
      name: file.name,
      fullPath: '/' + file.name,
      filesystem: fs,
      parent: root,
      file,
    });
    rootInfo.children.push(entry);
    return entry;
  };

  // Content Index API (https://wicg.github.io/content-index/)
  const CONTENT_CATEGORIES = ['', 'homepage', 'article', 'video', 'audio'];
  const contentIndexData = new WeakMap();
  class ContentIndex {
    constructor(...args) {
      if (args[0] !== token) throw illegal('ContentIndex');
      ownTag(this, 'ContentIndex');
      contentIndexData.set(this, args[1]);
    }
    add(description) {
      const ops = contentIndexData.get(this);
      if (!ops) return rejected(illegalOp('add', 'ContentIndex'));
      if (arguments.length < 1) {
        return rejected(new TypeErrorC("Failed to execute 'add' on 'ContentIndex': 1 argument required, but only 0 present."));
      }
      if (description == null || typeof description !== 'object') {
        return rejected(new TypeErrorC("Failed to execute 'add' on 'ContentIndex': The provided value is not of type 'ContentDescription'."));
      }
      for (const field of ['id', 'title', 'description', 'url']) {
        if (description[field] === undefined) {
          return rejected(new TypeErrorC(`Failed to execute 'add' on 'ContentIndex': Failed to read the '${field}' property from 'ContentDescription': Required member is undefined.`));
        }
      }
      const id = String(description.id);
      const title = String(description.title);
      const descText = String(description.description);
      const rawUrl = String(description.url);
      if (!id || !title || !descText || !rawUrl) {
        return rejected(new TypeErrorC("Failed to execute 'add' on 'ContentIndex': ID, title, description and url must be non-empty."));
      }
      const category = description.category === undefined ? '' : String(description.category);
      if (!CONTENT_CATEGORIES.includes(category)) {
        return rejected(new TypeErrorC(`Failed to execute 'add' on 'ContentIndex': The provided value '${category}' is not a valid enum value of type ContentCategory.`));
      }
      let resolvedUrl;
      try {
        resolvedUrl = new URLC(rawUrl, ops.baseURL);
      } catch (_) {
        return rejected(new TypeErrorC("Failed to execute 'add' on 'ContentIndex': Invalid URL."));
      }
      const scopeUrl = new URLC(ops.scope);
      if (resolvedUrl.origin !== scopeUrl.origin || !resolvedUrl.href.startsWith(scopeUrl.href)) {
        return rejected(new TypeErrorC("Failed to execute 'add' on 'ContentIndex': URL must be within service worker scope."));
      }
      const icons = [];
      if (description.icons !== undefined) {
        if (description.icons === null || typeof description.icons !== 'object' || typeof description.icons[Symbol.iterator] !== 'function') {
          return rejected(new TypeErrorC("Failed to execute 'add' on 'ContentIndex': Failed to read the 'icons' property from 'ContentDescription': The provided value cannot be converted to a sequence."));
        }
        for (const icon of description.icons) {
          if (icon == null || typeof icon !== 'object') {
            return rejected(new TypeErrorC("Failed to execute 'add' on 'ContentIndex': Invalid ImageResource."));
          }
          if (icon.src === undefined) {
            return rejected(new TypeErrorC("Failed to execute 'add' on 'ContentIndex': Failed to read the 'src' property from 'ImageResource': Required member is undefined."));
          }
          const src = String(icon.src);
          let iconUrl;
          try {
            iconUrl = new URLC(src, ops.baseURL);
          } catch (_) {
            return rejected(new TypeErrorC("Failed to execute 'add' on 'ContentIndex': Invalid icon URL."));
          }
          if (iconUrl.protocol !== 'http:' && iconUrl.protocol !== 'https:' && iconUrl.protocol !== 'data:' && iconUrl.protocol !== 'blob:') {
            return rejected(new TypeErrorC("Failed to execute 'add' on 'ContentIndex': Invalid icon URL scheme."));
          }
          const entry = { src };
          if (icon.sizes !== undefined) entry.sizes = String(icon.sizes);
          if (icon.type !== undefined) entry.type = String(icon.type);
          icons.push(entry);
        }
      }
      return ops.add({ id, title, description: descText, category, icons, url: rawUrl });
    }
    delete(id) {
      const ops = contentIndexData.get(this);
      if (!ops) return rejected(illegalOp('delete', 'ContentIndex'));
      if (arguments.length < 1) {
        return rejected(new TypeErrorC("Failed to execute 'delete' on 'ContentIndex': 1 argument required, but only 0 present."));
      }
      return ops.delete(String(id));
    }
    getAll() {
      const ops = contentIndexData.get(this);
      if (!ops) return rejected(illegalOp('getAll', 'ContentIndex'));
      return ops.getAll();
    }
  }
  enumerate(ContentIndex);
  tag(ContentIndex, 'ContentIndex');
  const makeContentIndex = (ops) => new ContentIndex(token, ops);

  // Web MIDI API (https://webaudio.github.io/web-midi-api/)
  const readonlyMaplike = (name) => {
    const data = new WeakMap();
    const mapOf = (self, what) => {
      const m = data.get(self);
      if (!m) throw illegalOp(what, name);
      return m;
    };
    class ReadOnlyMap {
      constructor(...args) {
        if (args[0] !== token) throw illegal(name);
        data.set(this, new MapC(args[1] || []));
      }
      get size() {
        return mapOf(this, 'size').size;
      }
      entries() {
        return mapOf(this, 'entries').entries();
      }
      keys() {
        return mapOf(this, 'keys').keys();
      }
      values() {
        return mapOf(this, 'values').values();
      }
      forEach(callback, thisArg = undefined) {
        const m = mapOf(this, 'forEach');
        if (arguments.length === 0) throw new TypeErrorC(`Failed to execute 'forEach' on '${name}': 1 argument required, but only 0 present.`);
        if (typeof callback !== 'function') throw new TypeErrorC(`Failed to execute 'forEach' on '${name}': The callback provided as parameter 1 is not a function.`);
        for (const [k, v] of m) callback.call(thisArg, v, k, this);
      }
      get(key) {
        const m = mapOf(this, 'get');
        if (arguments.length === 0) throw new TypeErrorC(`Failed to execute 'get' on '${name}': 1 argument required, but only 0 present.`);
        return m.get(`${key}`);
      }
      has(key) {
        const m = mapOf(this, 'has');
        if (arguments.length === 0) throw new TypeErrorC(`Failed to execute 'has' on '${name}': 1 argument required, but only 0 present.`);
        return m.has(`${key}`);
      }
    }
    defineProperty(ReadOnlyMap, 'name', { value: name, configurable: true });
    defineProperty(ReadOnlyMap.prototype, Symbol.iterator, {
      value: ReadOnlyMap.prototype.entries, writable: true, configurable: true,
    });
    enumerate(ReadOnlyMap);
    tag(ReadOnlyMap, name);
    return ReadOnlyMap;
  };
  const MIDIInputMap = readonlyMaplike('MIDIInputMap');
  const MIDIOutputMap = readonlyMaplike('MIDIOutputMap');

  const midiPortData = new WeakMap();
  class MIDIPort extends EventTargetC {
    constructor(...args) {
      if (args[0] !== token) throw illegal('MIDIPort');
      super();
      const opts = args[1] || {};
      ownTag(this, opts.tag || 'MIDIPort');
      midiPortData.set(this, {
        id: opts.id || '',
        manufacturer: opts.manufacturer ?? null,
        name: opts.name ?? null,
        type: opts.type || 'input',
        version: opts.version ?? null,
        state: opts.state || 'connected',
        connection: opts.connection || 'closed',
      });
    }
    get id() {
      const d = midiPortData.get(this);
      if (!d) throw illegalOp('id', 'MIDIPort');
      return d.id;
    }
    get manufacturer() {
      const d = midiPortData.get(this);
      if (!d) throw illegalOp('manufacturer', 'MIDIPort');
      return d.manufacturer;
    }
    get name() {
      const d = midiPortData.get(this);
      if (!d) throw illegalOp('name', 'MIDIPort');
      return d.name;
    }
    get type() {
      const d = midiPortData.get(this);
      if (!d) throw illegalOp('type', 'MIDIPort');
      return d.type;
    }
    get version() {
      const d = midiPortData.get(this);
      if (!d) throw illegalOp('version', 'MIDIPort');
      return d.version;
    }
    get state() {
      const d = midiPortData.get(this);
      if (!d) throw illegalOp('state', 'MIDIPort');
      return d.state;
    }
    get connection() {
      const d = midiPortData.get(this);
      if (!d) throw illegalOp('connection', 'MIDIPort');
      return d.connection;
    }
    open() {
      const d = midiPortData.get(this);
      if (!d) return rejected(illegalOp('open', 'MIDIPort'));
      d.connection = 'open';
      return resolved(this);
    }
    close() {
      const d = midiPortData.get(this);
      if (!d) return rejected(illegalOp('close', 'MIDIPort'));
      d.connection = 'closed';
      return resolved(this);
    }
  }
  speechHandler(MIDIPort.prototype, 'statechange', midiPortData, 'MIDIPort');
  enumerate(MIDIPort);
  tag(MIDIPort, 'MIDIPort');

  const midiInputData = new WeakSet();
  class MIDIInput extends MIDIPort {
    constructor(...args) {
      if (args[0] !== token) throw illegal('MIDIInput');
      super(token, { ...(args[1] || {}), type: 'input', tag: 'MIDIInput' });
      midiInputData.add(this);
    }
  }
  speechHandler(MIDIInput.prototype, 'midimessage', midiInputData, 'MIDIInput');
  enumerate(MIDIInput);
  tag(MIDIInput, 'MIDIInput');

  const midiOutputData = new WeakSet();
  class MIDIOutput extends MIDIPort {
    constructor(...args) {
      if (args[0] !== token) throw illegal('MIDIOutput');
      super(token, { ...(args[1] || {}), type: 'output', tag: 'MIDIOutput' });
      midiOutputData.add(this);
    }
    send(data, timestamp = 0) {
      if (!midiOutputData.has(this)) throw illegalOp('send', 'MIDIOutput');
      if (arguments.length < 1) {
        throw new TypeErrorC("Failed to execute 'send' on 'MIDIOutput': 1 argument required, but only 0 present.");
      }
      if (!iterable(data)) {
        throw new TypeErrorC("Failed to execute 'send' on 'MIDIOutput': The provided value cannot be converted to a sequence.");
      }
      for (const _b of data) { /* validate sequence iteration */ }
      void timestamp;
    }
    clear() {
      if (!midiOutputData.has(this)) throw illegalOp('clear', 'MIDIOutput');
    }
  }
  enumerate(MIDIOutput);
  tag(MIDIOutput, 'MIDIOutput');

  const midiAccessData = new WeakMap();
  class MIDIAccess extends EventTargetC {
    constructor(...args) {
      if (args[0] !== token) throw illegal('MIDIAccess');
      super();
      ownTag(this, 'MIDIAccess');
      midiAccessData.set(this, {
        inputs: new MIDIInputMap(token),
        outputs: new MIDIOutputMap(token),
        sysexEnabled: !!args[1],
      });
    }
    get inputs() {
      const s = midiAccessData.get(this);
      if (!s) throw illegalOp('inputs', 'MIDIAccess');
      return s.inputs;
    }
    get outputs() {
      const s = midiAccessData.get(this);
      if (!s) throw illegalOp('outputs', 'MIDIAccess');
      return s.outputs;
    }
    get sysexEnabled() {
      const s = midiAccessData.get(this);
      if (!s) throw illegalOp('sysexEnabled', 'MIDIAccess');
      return s.sysexEnabled;
    }
  }
  speechHandler(MIDIAccess.prototype, 'statechange', midiAccessData, 'MIDIAccess');
  enumerate(MIDIAccess);
  tag(MIDIAccess, 'MIDIAccess');

  const midiMessageEventData = new WeakMap();
  class MIDIMessageEvent extends EventC {
    constructor(type, init = undefined) {
      if (arguments.length < 1) throw new TypeErrorC("Failed to construct 'MIDIMessageEvent': 1 argument required, but only 0 present.");
      if (init !== undefined && init !== null && typeof init !== 'object') {
        throw new TypeErrorC("Failed to construct 'MIDIMessageEvent': The provided value is not of type 'MIDIMessageEventInit'.");
      }
      let data = null;
      if (init != null && init.data !== undefined && init.data !== null) {
        const v = init.data;
        if (!(v instanceof Uint8Array)) {
          throw new TypeErrorC("Failed to construct 'MIDIMessageEvent': Failed to read the 'data' property from 'MIDIMessageEventInit': Failed to convert value to 'Uint8Array'.");
        }
        if (!(v.buffer instanceof ArrayBuffer)) {
          throw new TypeErrorC("Failed to construct 'MIDIMessageEvent': Failed to read the 'data' property from 'MIDIMessageEventInit': The provided ArrayBufferView value must not be shared.");
        }
        data = v;
      }
      super(type, init);
      ownTag(this, 'MIDIMessageEvent');
      midiMessageEventData.set(this, { data });
    }
    get data() {
      const s = midiMessageEventData.get(this);
      if (!s) throw illegalOp('data', 'MIDIMessageEvent');
      return s.data;
    }
  }
  enumerate(MIDIMessageEvent, 1);
  tag(MIDIMessageEvent, 'MIDIMessageEvent');

  const midiConnectionEventData = new WeakMap();
  class MIDIConnectionEvent extends EventC {
    constructor(type, init = undefined) {
      if (arguments.length < 1) {
        throw new TypeErrorC("Failed to construct 'MIDIConnectionEvent': 1 argument required, but only 0 present.");
      }
      if (init !== undefined && init !== null && typeof init !== 'object') {
        throw new TypeErrorC("Failed to construct 'MIDIConnectionEvent': The provided value is not of type 'MIDIConnectionEventInit'.");
      }
      let port = null;
      if (init != null && init.port !== undefined && init.port !== null) {
        if (!midiPortData.has(init.port)) {
          throw new TypeErrorC("Failed to construct 'MIDIConnectionEvent': Failed to read the 'port' property from 'MIDIConnectionEventInit': Failed to convert value to 'MIDIPort'.");
        }
        port = init.port;
      }
      super(type, init);
      ownTag(this, 'MIDIConnectionEvent');
      midiConnectionEventData.set(this, { port });
    }
    get port() {
      const d = midiConnectionEventData.get(this);
      if (!d) throw illegalOp('port', 'MIDIConnectionEvent');
      return d.port;
    }
  }
  enumerate(MIDIConnectionEvent, 1);
  tag(MIDIConnectionEvent, 'MIDIConnectionEvent');

  const requestMIDIAccess = (options = undefined) => {
    if (options !== undefined && options !== null && typeof options !== 'object') {
      return rejected(new TypeErrorC("Failed to execute 'requestMIDIAccess' on 'Navigator': The provided value is not of type 'MIDIOptions'."));
    }
    const sysex = !!(options && options.sysex);
    return native.whenActivated(() => {
      if (!native.policy('midi')) {
        return rejected(new DOMExceptionC("Access to the feature 'midi' is disallowed by permissions policy.", 'SecurityError'));
      }
      return resolved(new MIDIAccess(token, sysex));
    });
  };

  const clipboardInstance = new Clipboard(token);
  const fireClipboardChange = (types, changeId) => {
    const ev = new ClipboardChangeEvent('clipboardchange', { types, changeId });
    clipboardInstance.dispatchEvent(ev);
  };

  let keyboard = null;
  let virtualKeyboard = null;
  let ink = null;
  let crashReport = null;
  let viewport = null;
  let windowControlsOverlay = null;
  let serial = null;
  let hid = null;
  let managed = null;
  let audioSessionInst = null;
  // Web NFC API (https://w3c.github.io/web-nfc/)
  const NDEF_MAX_DEPTH = 32;
  const NDEF_TEXT_ENCODINGS = new Set(['utf-8', 'utf-16', 'utf-16be', 'utf-16le']);
  const NDEF_KNOWN_TYPES = new Set(['empty', 'text', 'url', 'absolute-url', 'mime', 'unknown', 'smart-poster']);
  const ndefIsExternal = (t) => {
    if (typeof t !== 'string' || t.length > 255) return false;
    const colon = t.indexOf(':');
    if (colon <= 0 || colon === t.length - 1) return false;
    const domain = t.slice(0, colon);
    const local = t.slice(colon + 1);
    return /^[A-Za-z0-9.-]+$/.test(domain) && /^[A-Za-z0-9()+.,:=@;$_!*'-]+$/.test(local);
  };
  const ndefIsLocal = (t) => {
    if (typeof t !== 'string' || t.length < 2 || t.length - 1 > 255 || t[0] !== ':') return false;
    return /^:[a-z0-9][A-Za-z0-9()+.,:=@;$_!*'-]*$/.test(t);
  };
  const ndefCopyBuffer = (v) => {
    if (v instanceof ArrayBuffer) {
      const out = new Uint8Array(new ArrayBuffer(v.byteLength));
      out.set(new Uint8Array(v));
      return new DataView(out.buffer);
    }
    if (ArrayBuffer.isView(v)) {
      if (!(v.buffer instanceof ArrayBuffer)) {
        throw new TypeErrorC('The provided ArrayBufferView value must not be shared.');
      }
      const out = new Uint8Array(new ArrayBuffer(v.byteLength));
      out.set(new Uint8Array(v.buffer, v.byteOffset, v.byteLength));
      return new DataView(out.buffer);
    }
    return null;
  };
  const ndefIsMessageInit = (v) => v !== null && typeof v === 'object' && !(v instanceof ArrayBuffer) && !ArrayBuffer.isView(v) && 'records' in v;
  const ndefRecordData = new WeakMap();
  class NDEFRecord {
    constructor(...args) {
      let init, depth = 0, embedded = false;
      if (args[0] === token) {
        init = args[1];
        depth = args[2] || 0;
        embedded = !!args[3];
      } else {
        if (args.length < 1) throw new TypeErrorC("Failed to construct 'NDEFRecord': 1 argument required, but only 0 present.");
        init = args[0];
      }
      if (init === null || typeof init !== 'object') {
        throw new TypeErrorC("Failed to construct 'NDEFRecord': The provided value is not of type 'NDEFRecordInit'.");
      }
      if (init.recordType === undefined) {
        throw new TypeErrorC("Failed to construct 'NDEFRecord': Failed to read the 'recordType' property from 'NDEFRecordInit': Required member is undefined.");
      }
      const recordType = String(init.recordType);
      const isKnown = NDEF_KNOWN_TYPES.has(recordType);
      const isExternal = !isKnown && ndefIsExternal(recordType);
      const isLocal = !isKnown && !isExternal && ndefIsLocal(recordType);
      if (!isKnown && !isExternal && !isLocal) {
        throw new TypeErrorC(`Failed to construct 'NDEFRecord': Invalid recordType '${recordType}'.`);
      }
      if (isLocal && !embedded) {
        throw new TypeErrorC("Failed to construct 'NDEFRecord': A local type record must be embedded in another record.");
      }
      if (init.mediaType !== undefined && recordType !== 'mime') {
        throw new TypeErrorC("Failed to construct 'NDEFRecord': mediaType only applies to 'mime' records.");
      }
      if (recordType === 'empty' && init.id !== undefined) {
        throw new TypeErrorC("Failed to construct 'NDEFRecord': id does not apply to 'empty' records.");
      }
      const id = init.id === undefined ? null : String(init.id);
      let mediaType = null;
      let encoding = null;
      let lang = null;
      let data = null;
      let embeddedRecords = null;
      if (recordType === 'empty') {
        // All fields stay null.
      } else if (recordType === 'text') {
        const raw = init.data;
        if (typeof raw === 'string') {
          encoding = init.encoding === undefined ? 'utf-8' : String(init.encoding);
          if (encoding !== 'utf-8') {
            throw new TypeErrorC(`Failed to construct 'NDEFRecord': Invalid encoding '${encoding}' for string text record.`);
          }
          const bytes = new TextEncoder().encode(raw);
          const buf = new Uint8Array(new ArrayBuffer(bytes.byteLength));
          buf.set(bytes);
          data = new DataView(buf.buffer);
        } else {
          const dv = ndefCopyBuffer(raw);
          if (!dv) throw new TypeErrorC("Failed to construct 'NDEFRecord': Invalid data for 'text' record.");
          encoding = init.encoding === undefined ? 'utf-8' : String(init.encoding);
          if (!NDEF_TEXT_ENCODINGS.has(encoding)) {
            throw new TypeErrorC(`Failed to construct 'NDEFRecord': Invalid encoding '${encoding}' for 'text' record.`);
          }
          data = dv;
        }
        if (init.lang !== undefined) {
          lang = String(init.lang);
          if (lang.length >= 64) {
            throw new DOMExceptionC("Failed to construct 'NDEFRecord': lang length must be less than 64.", 'SyntaxError');
          }
        } else {
          const dl = typeof document !== 'undefined' && document.documentElement ? document.documentElement.getAttribute('lang') : null;
          lang = dl || 'en';
        }
      } else if (recordType === 'url' || recordType === 'absolute-url') {
        if (typeof init.data !== 'string') {
          throw new TypeErrorC(`Failed to construct 'NDEFRecord': data must be a string for '${recordType}' record.`);
        }
        try {
          new URL(init.data);
        } catch (_) {
          throw new DOMExceptionC(`Failed to construct 'NDEFRecord': Invalid URL '${init.data}'.`, 'SyntaxError');
        }
        const bytes = new TextEncoder().encode(init.data);
        const buf = new Uint8Array(new ArrayBuffer(bytes.byteLength));
        buf.set(bytes);
        data = new DataView(buf.buffer);
      } else if (recordType === 'mime') {
        mediaType = init.mediaType === undefined ? 'application/octet-stream' : String(init.mediaType);
        const dv = ndefCopyBuffer(init.data);
        if (!dv) throw new TypeErrorC("Failed to construct 'NDEFRecord': data must be a BufferSource for 'mime' record.");
        data = dv;
      } else if (recordType === 'unknown') {
        const dv = ndefCopyBuffer(init.data);
        if (!dv) throw new TypeErrorC("Failed to construct 'NDEFRecord': data must be a BufferSource for 'unknown' record.");
        data = dv;
      } else if (recordType === 'smart-poster') {
        if (!ndefIsMessageInit(init.data)) {
          throw new TypeErrorC("Failed to construct 'NDEFRecord': data must be an NDEFMessageInit for 'smart-poster' record.");
        }
        const msg = new NDEFMessage(token, init.data, depth + 1, true);
        const recs = msg.records;
        let uriCount = 0, typeCount = 0, sizeCount = 0, actCount = 0;
        for (const r of recs) {
          if (r.recordType === 'url' || r.recordType === 'absolute-url') uriCount++;
          else if (r.recordType === ':t') typeCount++;
          else if (r.recordType === ':s') {
            sizeCount++;
            if (!r.data || r.data.byteLength !== 4) throw new TypeErrorC("Smart-poster size record must be 4 bytes.");
          } else if (r.recordType === ':act') {
            actCount++;
            if (!r.data || r.data.byteLength !== 1) throw new TypeErrorC("Smart-poster action record must be 1 byte.");
          }
        }
        if (uriCount !== 1 || typeCount > 1 || sizeCount > 1 || actCount > 1) {
          throw new TypeErrorC("Invalid embedded records for 'smart-poster' record.");
        }
        embeddedRecords = recs;
      } else {
        const dv = ndefCopyBuffer(init.data);
        if (dv) {
          data = dv;
        } else if (ndefIsMessageInit(init.data)) {
          const msg = new NDEFMessage(token, init.data, depth + 1, true);
          embeddedRecords = msg.records;
        } else {
          throw new TypeErrorC(`Failed to construct 'NDEFRecord': Invalid data for '${recordType}' record.`);
        }
      }
      ownTag(this, 'NDEFRecord');
      ndefRecordData.set(this, { recordType, mediaType, id, data, encoding, lang, embeddedRecords });
    }
    get recordType() {
      const d = ndefRecordData.get(this);
      if (!d) throw illegalOp('recordType', 'NDEFRecord');
      return d.recordType;
    }
    get mediaType() {
      const d = ndefRecordData.get(this);
      if (!d) throw illegalOp('mediaType', 'NDEFRecord');
      return d.mediaType;
    }
    get id() {
      const d = ndefRecordData.get(this);
      if (!d) throw illegalOp('id', 'NDEFRecord');
      return d.id;
    }
    get data() {
      const d = ndefRecordData.get(this);
      if (!d) throw illegalOp('data', 'NDEFRecord');
      return d.data;
    }
    get encoding() {
      const d = ndefRecordData.get(this);
      if (!d) throw illegalOp('encoding', 'NDEFRecord');
      return d.encoding;
    }
    get lang() {
      const d = ndefRecordData.get(this);
      if (!d) throw illegalOp('lang', 'NDEFRecord');
      return d.lang;
    }
    toRecords() {
      const d = ndefRecordData.get(this);
      if (!d) throw illegalOp('toRecords', 'NDEFRecord');
      if (d.recordType !== 'smart-poster' && !ndefIsExternal(d.recordType) && !ndefIsLocal(d.recordType)) {
        throw new DOMExceptionC('Only smart-poster, external type and local type records could have embedded records.', 'NotSupportedError');
      }
      return d.embeddedRecords ? [...d.embeddedRecords] : null;
    }
  }
  enumerate(NDEFRecord);
  tag(NDEFRecord, 'NDEFRecord');
  defineProperty(NDEFRecord, 'length', { value: 1, configurable: true });

  const ndefMessageData = new WeakMap();
  class NDEFMessage {
    constructor(...args) {
      let init, depth = 1, embedded = false;
      if (args[0] === token) {
        init = args[1];
        depth = args[2];
        embedded = !!args[3];
      } else {
        if (args.length < 1) throw new TypeErrorC("Failed to construct 'NDEFMessage': 1 argument required, but only 0 present.");
        init = args[0];
      }
      if (depth > NDEF_MAX_DEPTH) {
        throw new TypeErrorC("Failed to construct 'NDEFMessage': Exceeded maximum NDEFMessage nesting limit.");
      }
      if (init === null || typeof init !== 'object') {
        throw new TypeErrorC("Failed to construct 'NDEFMessage': The provided value is not of type 'NDEFMessageInit'.");
      }
      if (!iterable(init.records)) {
        throw new TypeErrorC("Failed to construct 'NDEFMessage': Failed to read the 'records' property from 'NDEFMessageInit': The provided value cannot be converted to a sequence.");
      }
      const records = [];
      for (const r of init.records) {
        records.push(new NDEFRecord(token, r, depth, embedded));
      }
      if (records.length === 0) {
        throw new TypeErrorC("Failed to construct 'NDEFMessage': NDEFMessageInit#records cannot be empty.");
      }
      ownTag(this, 'NDEFMessage');
      ndefMessageData.set(this, freeze(records));
    }
    get records() {
      const recs = ndefMessageData.get(this);
      if (!recs) throw illegalOp('records', 'NDEFMessage');
      return recs;
    }
  }
  enumerate(NDEFMessage);
  tag(NDEFMessage, 'NDEFMessage');
  defineProperty(NDEFMessage, 'length', { value: 1, configurable: true });

  const ndefReadingEventData = new WeakMap();
  class NDEFReadingEvent extends EventC {
    constructor(type, init) {
      if (arguments.length < 2) {
        throw new TypeErrorC(`Failed to construct 'NDEFReadingEvent': 2 arguments required, but only ${arguments.length} present.`);
      }
      if (init === null || typeof init !== 'object') {
        throw new TypeErrorC("Failed to construct 'NDEFReadingEvent': The provided value is not of type 'NDEFReadingEventInit'.");
      }
      const msg = new NDEFMessage(token, init.message, 1, false);
      const serialNumber = init.serialNumber === undefined || init.serialNumber === null ? '' : String(init.serialNumber);
      super(String(type), init);
      ownTag(this, 'NDEFReadingEvent');
      ndefReadingEventData.set(this, { serialNumber, message: msg });
    }
    get serialNumber() {
      const d = ndefReadingEventData.get(this);
      if (!d) throw illegalOp('serialNumber', 'NDEFReadingEvent');
      return d.serialNumber;
    }
    get message() {
      const d = ndefReadingEventData.get(this);
      if (!d) throw illegalOp('message', 'NDEFReadingEvent');
      return d.message;
    }
  }
  enumerate(NDEFReadingEvent, 2);
  tag(NDEFReadingEvent, 'NDEFReadingEvent');

  const ndefReaderSet = new WeakSet();
  const checkNdefSignal = (options, allowNull, iface, op) => {
    if (options === undefined || options === null) return null;
    if (typeof options !== 'object') {
      throw new TypeErrorC(`Failed to execute '${op}' on '${iface}': The provided value is not of type 'object'.`);
    }
    const sig = options.signal;
    if (sig === undefined) return null;
    if (sig === null && allowNull) return null;
    if (typeof AbortSignal !== 'function' || !(sig instanceof AbortSignal)) {
      throw new TypeErrorC(`Failed to execute '${op}' on '${iface}': Failed to read the 'signal' property: Failed to convert value to 'AbortSignal'.`);
    }
    return sig;
  };
  const runNdefOp = (sig) => native.whenActivated(() => {
    if (sig && sig.aborted) {
      return rejected(new DOMExceptionC('The NFC operation was aborted.', 'AbortError'));
    }
    if (!native.topLevel()) {
      return rejected(new DOMExceptionC('WebNFC is only allowed in a top-level browsing context.', 'InvalidStateError'));
    }
    if (native.permissionState('nfc') === 'denied') {
      return rejected(new DOMExceptionC('NFC permission denied.', 'NotAllowedError'));
    }
    return rejected(new DOMExceptionC('NFC operations are not supported.', 'NotSupportedError'));
  });
  class NDEFReader extends EventTargetC {
    constructor() {
      super();
      ownTag(this, 'NDEFReader');
      ndefReaderSet.add(this);
    }
    scan(options = {}) {
      if (!ndefReaderSet.has(this)) return rejected(illegalOp('scan', 'NDEFReader'));
      try {
        const sig = checkNdefSignal(options, false, 'NDEFReader', 'scan');
        return runNdefOp(sig);
      } catch (e) {
        return rejected(e);
      }
    }
    write(message, options = {}) {
      if (!ndefReaderSet.has(this)) return rejected(illegalOp('write', 'NDEFReader'));
      if (arguments.length < 1) {
        return rejected(new TypeErrorC("Failed to execute 'write' on 'NDEFReader': 1 argument required, but only 0 present."));
      }
      try {
        const sig = checkNdefSignal(options, true, 'NDEFReader', 'write');
        if (typeof message === 'string') {
          new NDEFRecord({ recordType: 'text', data: message });
        } else if (message instanceof ArrayBuffer || ArrayBuffer.isView(message)) {
          if (!ndefCopyBuffer(message)) throw new TypeErrorC("Failed to execute 'write' on 'NDEFReader': Invalid BufferSource.");
        } else if (message !== null && typeof message === 'object') {
          new NDEFMessage(message);
        } else {
          throw new TypeErrorC("Failed to execute 'write' on 'NDEFReader': The provided value is not of type 'NDEFMessageSource'.");
        }
        return runNdefOp(sig);
      } catch (e) {
        return rejected(e);
      }
    }
    makeReadOnly(options = {}) {
      if (!ndefReaderSet.has(this)) return rejected(illegalOp('makeReadOnly', 'NDEFReader'));
      try {
        const sig = checkNdefSignal(options, true, 'NDEFReader', 'makeReadOnly');
        return runNdefOp(sig);
      } catch (e) {
        return rejected(e);
      }
    }
  }
  speechHandler(NDEFReader.prototype, 'reading', ndefReaderSet, 'NDEFReader');
  speechHandler(NDEFReader.prototype, 'readingerror', ndefReaderSet, 'NDEFReader');
  enumerate(NDEFReader);
  tag(NDEFReader, 'NDEFReader');

  // Shape Detection API (https://wicg.github.io/shape-detection-api/)
  const BARCODE_FORMATS = new Set([
    'aztec', 'code_128', 'code_39', 'code_93', 'codabar', 'data_matrix',
    'ean_13', 'ean_8', 'itf', 'pdf417', 'qr_code', 'unknown', 'upc_a', 'upc_e',
  ]);
  const detectShape = (self, set, iface, args) => {
    if (!set.has(self)) return rejected(illegalOp('detect', iface));
    if (args.length < 1) {
      return rejected(new TypeErrorC(`Failed to execute 'detect' on '${iface}': 1 argument required, but only 0 present.`));
    }
    const img = args[0];
    if (typeof globalThis.VideoFrame === 'function' && img instanceof globalThis.VideoFrame) {
      return rejected(new DOMExceptionC('VideoFrame image sources are not supported.', 'NotSupportedError'));
    }
    if (typeof globalThis.ImageData === 'function' && img instanceof globalThis.ImageData) {
      try {
        if (!img.data || img.data.buffer.byteLength === 0) {
          return rejected(new DOMExceptionC('The ImageData buffer has been detached.', 'InvalidStateError'));
        }
      } catch (_) {
        return rejected(new DOMExceptionC('The ImageData buffer has been detached.', 'InvalidStateError'));
      }
    }
    try {
      native.checkImageSource(img);
    } catch (e) {
      return rejected(e);
    }
    return resolved([]);
  };

  const faceDetectorSet = new WeakSet();
  class FaceDetector {
    constructor(options = {}) {
      if (options !== undefined && options !== null && typeof options !== 'object') {
        throw new TypeErrorC("Failed to construct 'FaceDetector': The provided value is not of type 'FaceDetectorOptions'.");
      }
      ownTag(this, 'FaceDetector');
      faceDetectorSet.add(this);
    }
    detect(image) {
      return detectShape(this, faceDetectorSet, 'FaceDetector', arguments);
    }
  }
  enumerate(FaceDetector);
  tag(FaceDetector, 'FaceDetector');

  const barcodeDetectorSet = new WeakSet();
  class BarcodeDetector {
    constructor(options = {}) {
      if (options !== undefined && options !== null && typeof options !== 'object') {
        throw new TypeErrorC("Failed to construct 'BarcodeDetector': The provided value is not of type 'BarcodeDetectorOptions'.");
      }
      if (options != null && options.formats !== undefined) {
        if (!iterable(options.formats)) {
          throw new TypeErrorC("Failed to construct 'BarcodeDetector': Failed to read the 'formats' property from 'BarcodeDetectorOptions': The provided value cannot be converted to a sequence.");
        }
        const formats = [];
        for (const f of options.formats) {
          const s = String(f);
          if (!BARCODE_FORMATS.has(s) || s === 'unknown') {
            throw new TypeErrorC(`Failed to construct 'BarcodeDetector': Invalid BarcodeFormat '${s}'.`);
          }
          formats.push(s);
        }
        if (formats.length === 0) {
          throw new TypeErrorC("Failed to construct 'BarcodeDetector': 'formats' sequence must not be empty.");
        }
      }
      ownTag(this, 'BarcodeDetector');
      barcodeDetectorSet.add(this);
    }
    static getSupportedFormats() {
      return resolved([]);
    }
    detect(image) {
      return detectShape(this, barcodeDetectorSet, 'BarcodeDetector', arguments);
    }
  }
  enumerate(BarcodeDetector);
  tag(BarcodeDetector, 'BarcodeDetector');
  defineProperty(BarcodeDetector, 'getSupportedFormats', { enumerable: true });

  const textDetectorSet = new WeakSet();
  class TextDetector {
    constructor() {
      ownTag(this, 'TextDetector');
      textDetectorSet.add(this);
    }
    static availability(options) {
      if (arguments.length < 1) {
        return rejected(new TypeErrorC("Failed to execute 'availability' on 'TextDetector': 1 argument required, but only 0 present."));
      }
      if (options === null || typeof options !== 'object' || !iterable(options.languages)) {
        return rejected(new TypeErrorC("Failed to execute 'availability' on 'TextDetector': Invalid 'TextDetectorOptions'."));
      }
      return resolved('unavailable');
    }
    static create(options = {}) {
      if (options !== undefined && options !== null && typeof options !== 'object') {
        return rejected(new TypeErrorC("Failed to execute 'create' on 'TextDetector': The provided value is not of type 'TextDetectorCreateOptions'."));
      }
      if (options != null && options.signal !== undefined) {
        if (typeof AbortSignal !== 'function' || !(options.signal instanceof AbortSignal)) {
          return rejected(new TypeErrorC("Failed to execute 'create' on 'TextDetector': Invalid 'signal'."));
        }
        if (options.signal.aborted) {
          return rejected(new DOMExceptionC('The operation was aborted.', 'AbortError'));
        }
      }
      return resolved(new TextDetector());
    }
    detect(image) {
      return detectShape(this, textDetectorSet, 'TextDetector', arguments);
    }
  }
  enumerate(TextDetector);
  tag(TextDetector, 'TextDetector');
  defineProperty(TextDetector, 'availability', { enumerable: true });
  defineProperty(TextDetector, 'create', { enumerable: true });

  // WebHID Device and Event interfaces (https://wicg.github.io/webhid/)
  const hidDeviceData = new WeakMap();
  class HIDDevice extends EventTargetC {
    constructor(...args) {
      if (args[0] !== token) throw illegal('HIDDevice');
      super();
      ownTag(this, 'HIDDevice');
      hidDeviceData.set(this, { opened: false, vendorId: 0, productId: 0, productName: '', collections: freeze([]) });
    }
    get opened() {
      const d = hidDeviceData.get(this);
      if (!d) throw illegalOp('opened', 'HIDDevice');
      return d.opened;
    }
    get vendorId() {
      const d = hidDeviceData.get(this);
      if (!d) throw illegalOp('vendorId', 'HIDDevice');
      return d.vendorId;
    }
    get productId() {
      const d = hidDeviceData.get(this);
      if (!d) throw illegalOp('productId', 'HIDDevice');
      return d.productId;
    }
    get productName() {
      const d = hidDeviceData.get(this);
      if (!d) throw illegalOp('productName', 'HIDDevice');
      return d.productName;
    }
    get collections() {
      const d = hidDeviceData.get(this);
      if (!d) throw illegalOp('collections', 'HIDDevice');
      return d.collections;
    }
    open() {
      const d = hidDeviceData.get(this);
      if (!d) return rejected(illegalOp('open', 'HIDDevice'));
      return rejected(new DOMExceptionC('Failed to open HID device.', 'NotAllowedError'));
    }
    close() {
      const d = hidDeviceData.get(this);
      if (!d) return rejected(illegalOp('close', 'HIDDevice'));
      d.opened = false;
      return resolved(undefined);
    }
    forget() {
      const d = hidDeviceData.get(this);
      if (!d) return rejected(illegalOp('forget', 'HIDDevice'));
      return resolved(undefined);
    }
    sendReport(reportId, data) {
      const d = hidDeviceData.get(this);
      if (!d) return rejected(illegalOp('sendReport', 'HIDDevice'));
      if (arguments.length < 2) return rejected(new TypeErrorC("Failed to execute 'sendReport' on 'HIDDevice': 2 arguments required."));
      return rejected(new DOMExceptionC('The device must be opened first.', 'InvalidStateError'));
    }
    sendFeatureReport(reportId, data) {
      const d = hidDeviceData.get(this);
      if (!d) return rejected(illegalOp('sendFeatureReport', 'HIDDevice'));
      if (arguments.length < 2) return rejected(new TypeErrorC("Failed to execute 'sendFeatureReport' on 'HIDDevice': 2 arguments required."));
      return rejected(new DOMExceptionC('The device must be opened first.', 'InvalidStateError'));
    }
    receiveFeatureReport(reportId) {
      const d = hidDeviceData.get(this);
      if (!d) return rejected(illegalOp('receiveFeatureReport', 'HIDDevice'));
      if (arguments.length < 1) return rejected(new TypeErrorC("Failed to execute 'receiveFeatureReport' on 'HIDDevice': 1 argument required."));
      return rejected(new DOMExceptionC('The device must be opened first.', 'InvalidStateError'));
    }
  }
  speechHandler(HIDDevice.prototype, 'inputreport', hidDeviceData, 'HIDDevice');
  enumerate(HIDDevice);
  tag(HIDDevice, 'HIDDevice');

  const hidConnData = new WeakMap();
  class HIDConnectionEvent extends EventC {
    constructor(type, init) {
      if (arguments.length < 2) throw new TypeErrorC(`Failed to construct 'HIDConnectionEvent': 2 arguments required, but only ${arguments.length} present.`);
      if (init === null || typeof init !== 'object') throw new TypeErrorC("Failed to construct 'HIDConnectionEvent': The provided value is not of type 'HIDConnectionEventInit'.");
      if (!hidDeviceData.has(init.device)) throw new TypeErrorC("Failed to construct 'HIDConnectionEvent': Failed to read the 'device' property from 'HIDConnectionEventInit': Failed to convert value to 'HIDDevice'.");
      super(String(type), init);
      ownTag(this, 'HIDConnectionEvent');
      hidConnData.set(this, init.device);
    }
    get device() {
      const d = hidConnData.get(this);
      if (!d) throw illegalOp('device', 'HIDConnectionEvent');
      return d;
    }
  }
  enumerate(HIDConnectionEvent);
  tag(HIDConnectionEvent, 'HIDConnectionEvent');
  defineProperty(HIDConnectionEvent, 'length', { value: 2, configurable: true });

  const hidInputData = new WeakMap();
  class HIDInputReportEvent extends EventC {
    constructor(type, init) {
      if (arguments.length < 2) throw new TypeErrorC(`Failed to construct 'HIDInputReportEvent': 2 arguments required, but only ${arguments.length} present.`);
      if (init === null || typeof init !== 'object') throw new TypeErrorC("Failed to construct 'HIDInputReportEvent': The provided value is not of type 'HIDInputReportEventInit'.");
      if (!hidDeviceData.has(init.device)) throw new TypeErrorC("Failed to construct 'HIDInputReportEvent': Failed to read the 'device' property from 'HIDInputReportEventInit': Failed to convert value to 'HIDDevice'.");
      if (!(init.data instanceof DataView)) throw new TypeErrorC("Failed to construct 'HIDInputReportEvent': Failed to read the 'data' property from 'HIDInputReportEventInit': Failed to convert value to 'DataView'.");
      super(String(type), init);
      ownTag(this, 'HIDInputReportEvent');
      hidInputData.set(this, { device: init.device, reportId: Number(init.reportId) & 0xff, data: init.data });
    }
    get device() {
      const d = hidInputData.get(this);
      if (!d) throw illegalOp('device', 'HIDInputReportEvent');
      return d.device;
    }
    get reportId() {
      const d = hidInputData.get(this);
      if (!d) throw illegalOp('reportId', 'HIDInputReportEvent');
      return d.reportId;
    }
    get data() {
      const d = hidInputData.get(this);
      if (!d) throw illegalOp('data', 'HIDInputReportEvent');
      return d.data;
    }
  }
  enumerate(HIDInputReportEvent);
  tag(HIDInputReportEvent, 'HIDInputReportEvent');
  defineProperty(HIDInputReportEvent, 'length', { value: 2, configurable: true });

  // Gamepad API (https://w3c.github.io/gamepad/ and extensions)
  const gamepadButtonData = new WeakMap();
  class GamepadButton {
    constructor(...args) {
      if (args[0] !== token) throw illegal('GamepadButton');
      ownTag(this, 'GamepadButton');
      gamepadButtonData.set(this, { pressed: false, touched: false, value: 0 });
    }
    get pressed() {
      const d = gamepadButtonData.get(this);
      if (!d) throw illegalOp('pressed', 'GamepadButton');
      return d.pressed;
    }
    get touched() {
      const d = gamepadButtonData.get(this);
      if (!d) throw illegalOp('touched', 'GamepadButton');
      return d.touched;
    }
    get value() {
      const d = gamepadButtonData.get(this);
      if (!d) throw illegalOp('value', 'GamepadButton');
      return d.value;
    }
  }
  enumerate(GamepadButton);
  tag(GamepadButton, 'GamepadButton');

  const gamepadHapticData = new WeakMap();
  class GamepadHapticActuator {
    constructor(...args) {
      if (args[0] !== token) throw illegal('GamepadHapticActuator');
      ownTag(this, 'GamepadHapticActuator');
      gamepadHapticData.set(this, freeze([]));
    }
    get effects() {
      const e = gamepadHapticData.get(this);
      if (!e) throw illegalOp('effects', 'GamepadHapticActuator');
      return e;
    }
    playEffect(type, params = {}) {
      if (!gamepadHapticData.has(this)) return rejected(illegalOp('playEffect', 'GamepadHapticActuator'));
      if (arguments.length < 1) return rejected(new TypeErrorC("Failed to execute 'playEffect' on 'GamepadHapticActuator': 1 argument required."));
      const s = String(type);
      if (s !== 'dual-rumble' && s !== 'trigger-rumble') {
        return rejected(new TypeErrorC(`Invalid GamepadHapticEffectType '${s}'.`));
      }
      return resolved('complete');
    }
    reset() {
      if (!gamepadHapticData.has(this)) return rejected(illegalOp('reset', 'GamepadHapticActuator'));
      return resolved('complete');
    }
    pulse(value, duration) {
      if (!gamepadHapticData.has(this)) return rejected(illegalOp('pulse', 'GamepadHapticActuator'));
      if (arguments.length < 2) return rejected(new TypeErrorC("Failed to execute 'pulse' on 'GamepadHapticActuator': 2 arguments required."));
      return resolved(false);
    }
  }
  enumerate(GamepadHapticActuator);
  tag(GamepadHapticActuator, 'GamepadHapticActuator');

  const gamepadPoseData = new WeakMap();
  class GamepadPose {
    constructor(...args) {
      if (args[0] !== token) throw illegal('GamepadPose');
      ownTag(this, 'GamepadPose');
      gamepadPoseData.set(this, {
        hasOrientation: false, hasPosition: false,
        position: null, linearVelocity: null, linearAcceleration: null,
        orientation: null, angularVelocity: null, angularAcceleration: null,
      });
    }
    get hasOrientation() { const d = gamepadPoseData.get(this); if (!d) throw illegalOp('hasOrientation', 'GamepadPose'); return d.hasOrientation; }
    get hasPosition() { const d = gamepadPoseData.get(this); if (!d) throw illegalOp('hasPosition', 'GamepadPose'); return d.hasPosition; }
    get position() { const d = gamepadPoseData.get(this); if (!d) throw illegalOp('position', 'GamepadPose'); return d.position; }
    get linearVelocity() { const d = gamepadPoseData.get(this); if (!d) throw illegalOp('linearVelocity', 'GamepadPose'); return d.linearVelocity; }
    get linearAcceleration() { const d = gamepadPoseData.get(this); if (!d) throw illegalOp('linearAcceleration', 'GamepadPose'); return d.linearAcceleration; }
    get orientation() { const d = gamepadPoseData.get(this); if (!d) throw illegalOp('orientation', 'GamepadPose'); return d.orientation; }
    get angularVelocity() { const d = gamepadPoseData.get(this); if (!d) throw illegalOp('angularVelocity', 'GamepadPose'); return d.angularVelocity; }
    get angularAcceleration() { const d = gamepadPoseData.get(this); if (!d) throw illegalOp('angularAcceleration', 'GamepadPose'); return d.angularAcceleration; }
  }
  enumerate(GamepadPose);
  tag(GamepadPose, 'GamepadPose');

  const gamepadData = new WeakMap();
  class Gamepad {
    constructor(...args) {
      if (args[0] !== token) throw illegal('Gamepad');
      ownTag(this, 'Gamepad');
      gamepadData.set(this, {
        id: '', index: 0, connected: false, timestamp: 0, mapping: '',
        axes: freeze([]), buttons: freeze([]), touches: freeze([]),
        vibrationActuator: new GamepadHapticActuator(token),
        hand: '', hapticActuators: freeze([]), pose: null,
      });
    }
    get id() { const d = gamepadData.get(this); if (!d) throw illegalOp('id', 'Gamepad'); return d.id; }
    get index() { const d = gamepadData.get(this); if (!d) throw illegalOp('index', 'Gamepad'); return d.index; }
    get connected() { const d = gamepadData.get(this); if (!d) throw illegalOp('connected', 'Gamepad'); return d.connected; }
    get timestamp() { const d = gamepadData.get(this); if (!d) throw illegalOp('timestamp', 'Gamepad'); return d.timestamp; }
    get mapping() { const d = gamepadData.get(this); if (!d) throw illegalOp('mapping', 'Gamepad'); return d.mapping; }
    get axes() { const d = gamepadData.get(this); if (!d) throw illegalOp('axes', 'Gamepad'); return d.axes; }
    get buttons() { const d = gamepadData.get(this); if (!d) throw illegalOp('buttons', 'Gamepad'); return d.buttons; }
    get touches() { const d = gamepadData.get(this); if (!d) throw illegalOp('touches', 'Gamepad'); return d.touches; }
    get vibrationActuator() { const d = gamepadData.get(this); if (!d) throw illegalOp('vibrationActuator', 'Gamepad'); return d.vibrationActuator; }
    get hand() { const d = gamepadData.get(this); if (!d) throw illegalOp('hand', 'Gamepad'); return d.hand; }
    get hapticActuators() { const d = gamepadData.get(this); if (!d) throw illegalOp('hapticActuators', 'Gamepad'); return d.hapticActuators; }
    get pose() { const d = gamepadData.get(this); if (!d) throw illegalOp('pose', 'Gamepad'); return d.pose; }
  }
  enumerate(Gamepad);
  tag(Gamepad, 'Gamepad');

  const gamepadEventData = new WeakMap();
  class GamepadEvent extends EventC {
    constructor(type, init = {}) {
      if (arguments.length < 1) throw new TypeErrorC("Failed to construct 'GamepadEvent': 1 argument required, but only 0 present.");
      if (init !== undefined && init !== null && typeof init !== 'object') throw new TypeErrorC("Failed to construct 'GamepadEvent': The provided value is not of type 'GamepadEventInit'.");
      let gamepad = null;
      if (init != null && init.gamepad !== undefined && init.gamepad !== null) {
        if (!gamepadData.has(init.gamepad)) throw new TypeErrorC("Failed to construct 'GamepadEvent': Failed to read the 'gamepad' property from 'GamepadEventInit': Failed to convert value to 'Gamepad'.");
        gamepad = init.gamepad;
      }
      super(String(type), init);
      ownTag(this, 'GamepadEvent');
      gamepadEventData.set(this, gamepad);
    }
    get gamepad() {
      if (!gamepadEventData.has(this)) throw illegalOp('gamepad', 'GamepadEvent');
      return gamepadEventData.get(this);
    }
  }
  enumerate(GamepadEvent);
  tag(GamepadEvent, 'GamepadEvent');
  defineProperty(GamepadEvent, 'length', { value: 1, configurable: true });

  return {
    geolocation: new Geolocation(token),
    Geolocation,
    GeolocationPosition,
    GeolocationCoordinates,
    GeolocationPositionError,
    userAgentData: new NavigatorUAData(token),
    NavigatorUAData,
    permissions: new Permissions(token),
    clipboard: clipboardInstance,
    fireClipboardChange,
    get audioSession() {
      return audioSessionInst ??= new AudioSession(token);
    },
    AudioSession,
    canShare,
    share,
    FileSystem,
    FileSystemEntry,
    FileSystemFileEntry,
    FileSystemDirectoryEntry,
    FileSystemDirectoryReader,
    makeFileSystemEntry,
    ContentIndex,
    makeContentIndex,
    makePushManager: () => new PushManager(token),
    windowPushManager: new PushManager(token),
    MIDIInputMap,
    MIDIOutputMap,
    MIDIPort,
    MIDIInput,
    MIDIOutput,
    MIDIConnectionEvent,
    get keyboard() {
      return keyboard ??= new Keyboard(token);
    },
    get virtualKeyboard() {
      return virtualKeyboard ??= new VirtualKeyboard(token);
    },
    get ink() {
      return ink ??= new Ink(token);
    },
    get crashReport() {
      return crashReport ??= new CrashReportContext(token);
    },
    get viewport() {
      return viewport ??= new Viewport(token);
    },
    get windowControlsOverlay() {
      return windowControlsOverlay ??= new WindowControlsOverlay(token);
    },
    WindowControlsOverlay,
    get serial() {
      return serial ??= new Serial(token);
    },
    get hid() {
      return hid ??= new HID(token);
    },
    get managed() {
      return managed ??= new NavigatorManagedData(token);
    },
    ClipboardItem,
    ClipboardChangeEvent,
    Notification,
    Clipboard,
    Permissions,
    PermissionStatus,
    Keyboard,
    KeyboardLayoutMap,
    VirtualKeyboard,
    Ink,
    DelegatedInkTrailPresenter,
    EyeDropper,
    PushManager,
    PushSubscription,
    PushSubscriptionOptions,
    PaymentManager,
    ServiceWorkerRegistration: WorkerServiceWorkerRegistration,
    LanguageModel,
    LanguageDetector,
    Summarizer,
    Translator,
    Writer,
    Rewriter,
    Proofreader,
    DecisionModel,
    SemanticEmbedder,
    CrashReportContext,
    Viewport,
    Serial,
    SerialPort,
    HID,
    MIDIInputMap,
    MIDIOutputMap,
    MIDIPort,
    MIDIInput,
    MIDIOutput,
    MIDIAccess,
    MIDIMessageEvent,
    MIDIConnectionEvent,
    requestMIDIAccess,
    NavigatorManagedData,
    SyncManager,
    PeriodicSyncManager,
    BackgroundFetchManager,
    BackgroundFetchRegistration,
    BackgroundFetchRecord,
    makeBackgroundFetchRegistration: (state) => new BackgroundFetchRegistration(token, state),
    makeBackgroundFetchRecord: (state) => new BackgroundFetchRecord(token, state),
    SpeechGrammar,
    SpeechGrammarList,
    SpeechRecognition,
    SpeechRecognitionErrorEvent,
    SpeechRecognitionAlternative,
    SpeechRecognitionResult,
    SpeechRecognitionResultList,
    SpeechRecognitionEvent,
    SpeechRecognitionPhrase,
    SpeechSynthesis,
    SpeechSynthesisVoice,
    SpeechSynthesisUtterance,
    SpeechSynthesisEvent,
    SpeechSynthesisErrorEvent,
    speechSynthesis: speechSynthesisInstance,
    NDEFMessage,
    NDEFRecord,
    NDEFReader,
    NDEFReadingEvent,
    FaceDetector,
    BarcodeDetector,
    TextDetector,
    HIDDevice,
    HIDConnectionEvent,
    HIDInputReportEvent,
  };
})
