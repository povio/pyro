// WebUSB (https://wicg.github.io/webusb/) for one realm: USB, USBDevice and the descriptor, transfer-result and
// USBConnectionEvent interfaces, plus the WebUSB Testing API (https://wicg.github.io/webusb/test/) when the embedder
// turned test APIs on. usb.rs gives this module:
//   native.testApis()      the embedder turned the spec test APIs on (`navigator.usb.test` exists only then)
//   native.active()        the realm's document is fully active
//   native.allowed(report) Permissions Policy `usb` allows this realm (report: also queue a violation report)
//   native.opaqueTop()     the top-level origin is opaque (WebUSB is blocked there)
//   native.activation()    the document has transient user activation
// No host USB stack exists, so the devices are the Testing API's fake ones; the USBDevice rules below (open/close,
// configurations, interface claims, endpoint lookup, transfer limits) are the page-facing algorithms and run the same
// on them as on a real device. The fake backend answers as the WebUSB test polyfill's FakeDevice does.
(function (native) {
  'use strict';
  const O = Object, PromiseC = Promise, TypeErrorC = TypeError, RangeErrorC = RangeError, DOMExceptionC = DOMException;
  const apply = Reflect.apply, define = O.defineProperty, getDesc = O.getOwnPropertyDescriptor;
  const EventC = Event, EventTargetC = EventTarget, MapC = Map, WeakMapC = WeakMap, ArrayC = Array;
  const dispatchEvent = EventTarget.prototype.dispatchEvent;
  const setTimeoutC = globalThis.setTimeout;
  const reportError = globalThis.reportError;
  // A task, as the Testing API's own timers are (never a synchronous call).
  const defer = (f) => apply(setTimeoutC, globalThis, [f, 0]);
  const jsonStringify = JSON.stringify, jsonParse = JSON.parse;
  const abByteLength = getDesc(ArrayBuffer.prototype, 'byteLength').get;
  const viewByteLength = getDesc(O.getPrototypeOf(Uint8Array.prototype), 'byteLength').get;
  const dvByteLength = getDesc(DataView.prototype, 'byteLength').get;
  const isWindow = typeof Window === 'function' && globalThis instanceof Window;

  const dom = (name, message) => new DOMExceptionC(message, name);
  const illegal = (what) => new TypeErrorC(`Failed to construct '${what}': Illegal constructor`);
  const invalid = (what) => new TypeErrorC(`Failed to execute '${what}' on 'USBDevice': Illegal invocation`);
  const isObject = (v) => v !== null && (typeof v === 'object' || typeof v === 'function');
  const modulo = (v, bits) => {
    v = +v;
    if (!isFinite(v)) return 0;
    const m = 2 ** bits;
    return ((Math.trunc(v) % m) + m) % m;
  };
  const octet = (v) => modulo(v, 8);
  const ushort = (v) => modulo(v, 16);
  const enumOf = (v, list, type) => {
    const s = `${v}`;
    if (!list.includes(s)) throw new TypeErrorC(`The provided value '${s}' is not a valid enum value of type ${type}.`);
    return s;
  };
  const text = (v) => (v === undefined || v === null ? null : `${v}`);

  // BufferSource that is not shared: its byte length (0 for a detached buffer, as a detached one is empty); else TypeError.
  const bufferLength = (v, what) => {
    if (isObject(v)) {
      try { return apply(abByteLength, v, []); } catch (_) { /* not an ArrayBuffer */ }
      try { return apply(viewByteLength, v, []); } catch (_) { /* not a typed array */ }
      try { return apply(dvByteLength, v, []); } catch (_) { /* not a DataView */ }
    }
    throw new TypeErrorC(`${what}: The provided value is not of type '(ArrayBuffer or ArrayBufferView)'.`);
  };

  const LIMIT = 33554432; // The most one transfer may move (Chrome's kTransferLengthLimit, 32 MiB).
  const PROTECTED_CLASSES = [0x01, 0x03, 0x08, 0x0b, 0x0e, 0x10, 0xe0];
  const STATUSES = ['ok', 'stall', 'babble'];
  const REQUEST_TYPES = ['standard', 'class', 'vendor'];
  const RECIPIENTS = ['device', 'interface', 'endpoint', 'other'];
  const DIRECTIONS = ['in', 'out'];

  const brand = (map, self, check) => {
    const v = map.get(self);
    if (v === undefined) throw check();
    return v;
  };

  // ---- the four descriptor interfaces ---------------------------------------------------------------
  // Their public constructors look the descriptor up in the device the way the spec says (RangeError when it has none), and
  // a device builds its tree with them, so `device.configuration`, `interface.alternate` ... are the objects of the
  // `configurations`, `interfaces`, `alternates` arrays ([SameObject]).
  const devices = new WeakMapC();      // USBDevice -> state
  const configurations = new WeakMapC(); // USBConfiguration -> { device, raw, interfaces }
  const interfaces = new WeakMapC();     // USBInterface -> { device, config, raw, alternates }
  const alternates = new WeakMapC();     // USBAlternateInterface -> { raw, endpoints }
  const endpoints = new WeakMapC();      // USBEndpoint -> raw

  const stateOf = (self, what) => brand(devices, self, () => invalid(what));
  const deviceOf = (value, what) => {
    const D = isObject(value) ? devices.get(value) : undefined;
    if (D === undefined) throw new TypeErrorC(`${what}: parameter 1 is not of type 'USBDevice'.`);
    return D;
  };
  const argc = (n, got, what) => {
    if (got < n) throw new TypeErrorC(`Failed to construct '${what}': ${n} arguments required, but only ${got} present.`);
  };

  class USBEndpoint {
    constructor(alternate, endpointNumber, direction) {
      argc(3, arguments.length, 'USBEndpoint');
      const A = isObject(alternate) ? alternates.get(alternate) : undefined;
      if (A === undefined) throw new TypeErrorC("Failed to construct 'USBEndpoint': parameter 1 is not of type 'USBAlternateInterface'.");
      const number = octet(endpointNumber);
      const dir = enumOf(direction, DIRECTIONS, 'USBDirection');
      const raw = A.raw.endpoints.find((e) => e.endpointNumber === number && e.direction === dir);
      if (raw === undefined) throw new RangeErrorC('Invalid endpoint number.');
      endpoints.set(this, raw);
    }
    get endpointNumber() { return brand(endpoints, this, () => invalid('endpointNumber')).endpointNumber; }
    get direction() { return brand(endpoints, this, () => invalid('direction')).direction; }
    get type() { return brand(endpoints, this, () => invalid('type')).type; }
    get packetSize() { return brand(endpoints, this, () => invalid('packetSize')).packetSize; }
  }

  class USBAlternateInterface {
    constructor(usbInterface, alternateSetting) {
      argc(2, arguments.length, 'USBAlternateInterface');
      const I = isObject(usbInterface) ? interfaces.get(usbInterface) : undefined;
      if (I === undefined) throw new TypeErrorC("Failed to construct 'USBAlternateInterface': parameter 1 is not of type 'USBInterface'.");
      const setting = octet(alternateSetting);
      const raw = I.raw.alternates.find((a) => a.alternateSetting === setting);
      if (raw === undefined) throw new RangeErrorC('Invalid alternate setting.');
      const state = { raw, endpoints: null };
      alternates.set(this, state);
      state.endpoints = O.freeze(raw.endpoints.map((e) => new USBEndpoint(this, e.endpointNumber, e.direction)));
    }
    get alternateSetting() { return brand(alternates, this, () => invalid('alternateSetting')).raw.alternateSetting; }
    get interfaceClass() { return brand(alternates, this, () => invalid('interfaceClass')).raw.interfaceClass; }
    get interfaceSubclass() { return brand(alternates, this, () => invalid('interfaceSubclass')).raw.interfaceSubclass; }
    get interfaceProtocol() { return brand(alternates, this, () => invalid('interfaceProtocol')).raw.interfaceProtocol; }
    get interfaceName() { return brand(alternates, this, () => invalid('interfaceName')).raw.interfaceName; }
    get endpoints() { return brand(alternates, this, () => invalid('endpoints')).endpoints; }
  }

  class USBInterface {
    constructor(configuration, interfaceNumber) {
      argc(2, arguments.length, 'USBInterface');
      const C = isObject(configuration) ? configurations.get(configuration) : undefined;
      if (C === undefined) throw new TypeErrorC("Failed to construct 'USBInterface': parameter 1 is not of type 'USBConfiguration'.");
      const number = octet(interfaceNumber);
      const raw = C.raw.interfaces.find((i) => i.interfaceNumber === number);
      if (raw === undefined) throw new RangeErrorC('Invalid interface number.');
      const state = { device: C.device, config: C.raw, raw, alternates: null };
      interfaces.set(this, state);
      state.alternates = O.freeze(raw.alternates.map((a) => new USBAlternateInterface(this, a.alternateSetting)));
    }
    get interfaceNumber() { return brand(interfaces, this, () => invalid('interfaceNumber')).raw.interfaceNumber; }
    get alternates() { return brand(interfaces, this, () => invalid('alternates')).alternates; }
    // The selected alternate setting while the interface is claimed, else the one with setting 0.
    get alternate() {
      const I = brand(interfaces, this, () => invalid('alternate'));
      const setting = claimedSetting(I);
      const want = setting === undefined ? 0 : setting;
      return I.alternates.find((a) => alternates.get(a).raw.alternateSetting === want) || null;
    }
    get claimed() { return claimedSetting(brand(interfaces, this, () => invalid('claimed'))) !== undefined; }
  }
  const claimedSetting = (I) => {
    const D = I.device;
    return D.config === I.config.configurationValue ? D.claimed.get(I.raw.interfaceNumber) : undefined;
  };

  class USBConfiguration {
    constructor(device, configurationValue) {
      argc(2, arguments.length, 'USBConfiguration');
      const D = deviceOf(device, "Failed to construct 'USBConfiguration'");
      const value = octet(configurationValue);
      const raw = D.info.configurations.find((c) => c.configurationValue === value);
      if (raw === undefined) throw new RangeErrorC('Invalid configuration value.');
      const state = { device: D, raw, interfaces: null };
      configurations.set(this, state);
      state.interfaces = O.freeze(raw.interfaces.map((i) => new USBInterface(this, i.interfaceNumber)));
    }
    get configurationValue() { return brand(configurations, this, () => invalid('configurationValue')).raw.configurationValue; }
    get configurationName() { return brand(configurations, this, () => invalid('configurationName')).raw.configurationName; }
    get interfaces() { return brand(configurations, this, () => invalid('interfaces')).interfaces; }
  }

  // ---- transfer results --------------------------------------------------------------------------------
  const inResults = new WeakMapC(), outResults = new WeakMapC();
  const isoInPackets = new WeakMapC(), isoInResults = new WeakMapC();
  const isoOutPackets = new WeakMapC(), isoOutResults = new WeakMapC();
  const status = (v, what) => {
    if (!STATUSES.includes(`${v}`)) {
      throw new TypeErrorC(`Failed to construct '${what}': The provided value '${v}' is not a valid enum value of type USBTransferStatus.`);
    }
    return `${v}`;
  };
  const dataView = (v, what) => {
    if (v === undefined || v === null) return null;
    if (!isObject(v)) throw new TypeErrorC(`Failed to construct '${what}': parameter 2 is not of type 'DataView'.`);
    try { apply(dvByteLength, v, []); } catch (_) {
      throw new TypeErrorC(`Failed to construct '${what}': parameter 2 is not of type 'DataView'.`);
    }
    return v;
  };
  const written = (v) => (v === undefined ? 0 : modulo(v, 32));

  class USBInTransferResult {
    constructor(statusValue, data) {
      argc(1, arguments.length, 'USBInTransferResult');
      const st = status(statusValue, 'USBInTransferResult');
      inResults.set(this, { status: st, data: dataView(data, 'USBInTransferResult') });
    }
    get data() { return brand(inResults, this, () => invalid('data')).data; }
    get status() { return brand(inResults, this, () => invalid('status')).status; }
  }
  class USBOutTransferResult {
    constructor(statusValue, bytesWritten) {
      argc(1, arguments.length, 'USBOutTransferResult');
      outResults.set(this, { status: status(statusValue, 'USBOutTransferResult'), bytesWritten: written(bytesWritten) });
    }
    get bytesWritten() { return brand(outResults, this, () => invalid('bytesWritten')).bytesWritten; }
    get status() { return brand(outResults, this, () => invalid('status')).status; }
  }
  class USBIsochronousInTransferPacket {
    constructor(statusValue, data) {
      argc(1, arguments.length, 'USBIsochronousInTransferPacket');
      const st = status(statusValue, 'USBIsochronousInTransferPacket');
      isoInPackets.set(this, { status: st, data: dataView(data, 'USBIsochronousInTransferPacket') });
    }
    get data() { return brand(isoInPackets, this, () => invalid('data')).data; }
    get status() { return brand(isoInPackets, this, () => invalid('status')).status; }
  }
  class USBIsochronousInTransferResult {
    constructor(packets, data) {
      argc(1, arguments.length, 'USBIsochronousInTransferResult');
      if (!isObject(packets) || typeof packets[Symbol.iterator] !== 'function') {
        throw new TypeErrorC("Failed to construct 'USBIsochronousInTransferResult': The provided value cannot be converted to a sequence.");
      }
      const list = [];
      for (const p of packets) {
        if (!isObject(p) || !isoInPackets.has(p)) {
          throw new TypeErrorC("Failed to construct 'USBIsochronousInTransferResult': Failed to convert value to 'USBIsochronousInTransferPacket'.");
        }
        list.push(p);
      }
      isoInResults.set(this, { packets: O.freeze(list), data: dataView(data, 'USBIsochronousInTransferResult') });
    }
    get data() { return brand(isoInResults, this, () => invalid('data')).data; }
    get packets() { return brand(isoInResults, this, () => invalid('packets')).packets; }
  }
  class USBIsochronousOutTransferPacket {
    constructor(statusValue, bytesWritten) {
      argc(1, arguments.length, 'USBIsochronousOutTransferPacket');
      isoOutPackets.set(this, { status: status(statusValue, 'USBIsochronousOutTransferPacket'), bytesWritten: written(bytesWritten) });
    }
    get bytesWritten() { return brand(isoOutPackets, this, () => invalid('bytesWritten')).bytesWritten; }
    get status() { return brand(isoOutPackets, this, () => invalid('status')).status; }
  }
  class USBIsochronousOutTransferResult {
    constructor(packets) {
      argc(1, arguments.length, 'USBIsochronousOutTransferResult');
      if (!isObject(packets) || typeof packets[Symbol.iterator] !== 'function') {
        throw new TypeErrorC("Failed to construct 'USBIsochronousOutTransferResult': The provided value cannot be converted to a sequence.");
      }
      const list = [];
      for (const p of packets) {
        if (!isObject(p) || !isoOutPackets.has(p)) {
          throw new TypeErrorC("Failed to construct 'USBIsochronousOutTransferResult': Failed to convert value to 'USBIsochronousOutTransferPacket'.");
        }
        list.push(p);
      }
      isoOutResults.set(this, { packets: O.freeze(list) });
    }
    get packets() { return brand(isoOutResults, this, () => invalid('packets')).packets; }
  }

  // ---- USBDevice -------------------------------------------------------------------------------------------
  let constructing = false;
  class USBDevice {
    constructor() {
      if (!constructing) throw illegal('USBDevice');
    }
    get usbVersionMajor() { return stateOf(this, 'usbVersionMajor').info.usbVersionMajor; }
    get usbVersionMinor() { return stateOf(this, 'usbVersionMinor').info.usbVersionMinor; }
    get usbVersionSubminor() { return stateOf(this, 'usbVersionSubminor').info.usbVersionSubminor; }
    get deviceClass() { return stateOf(this, 'deviceClass').info.deviceClass; }
    get deviceSubclass() { return stateOf(this, 'deviceSubclass').info.deviceSubclass; }
    get deviceProtocol() { return stateOf(this, 'deviceProtocol').info.deviceProtocol; }
    get vendorId() { return stateOf(this, 'vendorId').info.vendorId; }
    get productId() { return stateOf(this, 'productId').info.productId; }
    get deviceVersionMajor() { return stateOf(this, 'deviceVersionMajor').info.deviceVersionMajor; }
    get deviceVersionMinor() { return stateOf(this, 'deviceVersionMinor').info.deviceVersionMinor; }
    get deviceVersionSubminor() { return stateOf(this, 'deviceVersionSubminor').info.deviceVersionSubminor; }
    get manufacturerName() { return stateOf(this, 'manufacturerName').info.manufacturerName; }
    get productName() { return stateOf(this, 'productName').info.productName; }
    get serialNumber() { return stateOf(this, 'serialNumber').info.serialNumber; }
    get configurations() { return stateOf(this, 'configurations').configurations; }
    get configuration() {
      const D = stateOf(this, 'configuration');
      if (D.config === null) return null;
      return D.configurations.find((c) => configurations.get(c).raw.configurationValue === D.config) || null;
    }
    get opened() { return stateOf(this, 'opened').opened; }

    open() {
      return run(this, 'open', (D) => {
        ensureQuiet(D, true);
        ensureConnected(D);
        if (D.opened) return undefined;
        return change(D, () => { D.opened = true; });
      });
    }
    close() {
      return run(this, 'close', (D) => {
        ensureQuiet(D, true);
        ensureConnected(D);
        if (!D.opened) return undefined;
        return change(D, () => { closeDevice(D); });
      });
    }
    forget() {
      return run(this, 'forget', (D) => {
        ensureQuiet(D, true);
        // The permission goes: the device is no longer listed until the user picks it again.
        D.forgotten = true;
        if (D.opened && !D.disconnected) return change(D, () => { closeDevice(D); });
        return undefined;
      });
    }
    selectConfiguration(configurationValue) {
      return run(this, 'selectConfiguration', (D) => {
        const value = octet(configurationValue);
        ensureQuiet(D, true);
        ensureOpen(D);
        if (!D.info.configurations.some((c) => c.configurationValue === value)) {
          throw dom('NotFoundError', 'The configuration value provided is not supported by the device.');
        }
        if (D.config === value) return undefined;
        // Selecting another configuration releases the interfaces of the previous one.
        return change(D, () => { D.config = value; D.claimed.clear(); });
      });
    }
    claimInterface(interfaceNumber) {
      return run(this, 'claimInterface', (D) => {
        const n = octet(interfaceNumber);
        ensureQuiet(D, false);
        ensureOpen(D);
        ensureConfigured(D);
        const iface = findInterface(D, n);
        ensureIdleInterface(D, n);
        if (D.claimed.has(n)) return undefined;
        return changeInterface(D, n, () => {
          if (iface.alternates.some((a) => PROTECTED_CLASSES.includes(a.interfaceClass))) {
            throw dom('SecurityError', 'The requested interface implements a protected class.');
          }
          D.claimed.set(n, 0);
        });
      });
    }
    releaseInterface(interfaceNumber) {
      return run(this, 'releaseInterface', (D) => {
        const n = octet(interfaceNumber);
        ensureQuiet(D, false);
        ensureOpen(D);
        ensureConfigured(D);
        findInterface(D, n);
        ensureIdleInterface(D, n);
        if (!D.claimed.has(n)) return undefined;
        return changeInterface(D, n, () => { D.claimed.delete(n); });
      });
    }
    selectAlternateInterface(interfaceNumber, alternateSetting) {
      return run(this, 'selectAlternateInterface', (D) => {
        const n = octet(interfaceNumber), setting = octet(alternateSetting);
        ensureQuiet(D, false);
        ensureOpen(D);
        ensureConfigured(D);
        const iface = findInterface(D, n);
        ensureIdleInterface(D, n);
        if (!D.claimed.has(n)) throw dom('InvalidStateError', 'The interface must be claimed first.');
        if (!iface.alternates.some((a) => a.alternateSetting === setting)) {
          throw dom('NotFoundError', 'The alternate setting provided is not supported by the device.');
        }
        return changeInterface(D, n, () => { D.claimed.set(n, setting); });
      });
    }
    reset() {
      return run(this, 'reset', (D) => {
        ensureQuiet(D, true);
        ensureOpen(D);
        return change(D, () => {});
      });
    }
    clearHalt(direction, endpointNumber) {
      return run(this, 'clearHalt', (D) => {
        const dir = enumOf(direction, DIRECTIONS, 'USBDirection');
        const number = octet(endpointNumber);
        ensureQuiet(D, true);
        ensureOpen(D);
        ensureConfigured(D);
        findEndpoint(D, dir, number);
        return undefined;
      });
    }
    controlTransferIn(setup, length) {
      return run(this, 'controlTransferIn', (D) => {
        const s = controlSetup(setup, 'controlTransferIn');
        const size = ushort(length);
        controlChecks(D, s);
        return later(() => {
          // The fake device answers with its request echoed (length, request, value, index), as much of it as was asked for.
          const echo = new Uint8Array([size >> 8, size & 0xff, s.request, s.value >> 8, s.value & 0xff, s.index >> 8, s.index & 0xff]);
          return new USBInTransferResult('ok', new DataView(echo.slice(0, Math.min(size, echo.length)).buffer));
        });
      });
    }
    controlTransferOut(setup) {
      const data = arguments[1];
      return run(this, 'controlTransferOut', (D) => {
        const s = controlSetup(setup, 'controlTransferOut');
        const size = data === undefined ? 0 : bufferLength(data, "Failed to execute 'controlTransferOut' on 'USBDevice'");
        controlChecks(D, s);
        if (size > LIMIT) throw dom('DataError', 'The transfer size exceeds the limit.');
        return later(() => new USBOutTransferResult('ok', size));
      });
    }
    transferIn(endpointNumber, length) {
      return run(this, 'transferIn', (D) => {
        const number = octet(endpointNumber);
        const size = modulo(length, 32);
        ensureTransferable(D);
        findEndpoint(D, 'in', number);
        if (size > LIMIT) throw dom('DataError', 'The transfer size exceeds the limit.');
        return later(() => {
          const bytes = new Uint8Array(size);
          for (let i = 0; i < size; i++) bytes[i] = i & 0xff;
          return new USBInTransferResult('ok', new DataView(bytes.buffer));
        });
      });
    }
    transferOut(endpointNumber, data) {
      return run(this, 'transferOut', (D) => {
        const number = octet(endpointNumber);
        const size = bufferLength(data, "Failed to execute 'transferOut' on 'USBDevice'");
        ensureTransferable(D);
        findEndpoint(D, 'out', number);
        if (size > LIMIT) throw dom('DataError', 'The transfer size exceeds the limit.');
        return later(() => new USBOutTransferResult('ok', size));
      });
    }
    isochronousTransferIn(endpointNumber, packetLengths) {
      return run(this, 'isochronousTransferIn', (D) => {
        const number = octet(endpointNumber);
        const lengths = packetSizes(packetLengths, 'isochronousTransferIn');
        ensureTransferable(D);
        findEndpoint(D, 'in', number);
        const total = lengths.reduce((a, b) => a + b, 0);
        if (total > LIMIT) throw dom('DataError', 'The transfer size exceeds the limit.');
        return later(() => {
          const bytes = new Uint8Array(total);
          const packets = [];
          let offset = 0;
          for (const len of lengths) {
            for (let j = 0; j < len; j++) bytes[offset + j] = j & 0xff;
            packets.push(new USBIsochronousInTransferPacket('ok', new DataView(bytes.buffer, offset, len)));
            offset += len;
          }
          return new USBIsochronousInTransferResult(packets, new DataView(bytes.buffer));
        });
      });
    }
    isochronousTransferOut(endpointNumber, data, packetLengths) {
      return run(this, 'isochronousTransferOut', (D) => {
        const number = octet(endpointNumber);
        const size = bufferLength(data, "Failed to execute 'isochronousTransferOut' on 'USBDevice'");
        const lengths = packetSizes(packetLengths, 'isochronousTransferOut');
        ensureTransferable(D);
        findEndpoint(D, 'out', number);
        const total = lengths.reduce((a, b) => a + b, 0);
        if (total > LIMIT || total !== size) throw dom('DataError', 'The transfer size exceeds the limit or does not match the packet lengths.');
        return later(() => new USBIsochronousOutTransferResult(lengths.map((len) => new USBIsochronousOutTransferPacket('ok', len))));
      });
    }
  }

  // Runs a promise-returning operation: a thrown error (brand check, conversion, the checks) rejects the promise.
  function run(self, what, body) {
    try {
      const D = stateOf(self, what);
      return PromiseC.resolve(body(D));
    } catch (e) {
      return PromiseC.reject(e);
    }
  }
  // The device answers on a later microtask, as a backend would.
  const later = (f) => PromiseC.resolve().then(f);
  // An operation that changes the device's state: no other one starts until it is done.
  function change(D, apply_) {
    D.deviceBusy = true;
    return later(() => {
      D.deviceBusy = false;
      if (D.disconnected) throw dom('NotFoundError', 'The device was disconnected.');
      apply_();
    });
  }
  function changeInterface(D, n, apply_) {
    D.interfaceBusy.add(n);
    return later(() => {
      D.interfaceBusy.delete(n);
      if (D.disconnected) throw dom('NotFoundError', 'The device was disconnected.');
      apply_();
    });
  }
  function closeDevice(D) {
    D.opened = false;
    D.claimed.clear();
  }
  function ensureQuiet(D, interfacesToo) {
    if (D.deviceBusy) throw dom('InvalidStateError', 'An operation that changes the device state is in progress.');
    if (interfacesToo && D.interfaceBusy.size) throw dom('InvalidStateError', 'An operation that changes interface state is in progress.');
  }
  function ensureConnected(D) {
    if (D.disconnected) throw dom('NotFoundError', 'The device was disconnected.');
  }
  function ensureOpen(D) {
    ensureConnected(D);
    if (!D.opened) throw dom('InvalidStateError', 'The device must be opened first.');
  }
  function ensureConfigured(D) {
    if (D.config === null) throw dom('InvalidStateError', 'The device must have a configuration selected.');
  }
  function ensureIdleInterface(D, n) {
    if (D.interfaceBusy.has(n)) throw dom('InvalidStateError', 'An operation that changes interface state is in progress.');
  }
  const currentConfig = (D) => D.info.configurations.find((c) => c.configurationValue === D.config);
  function findInterface(D, n) {
    const iface = currentConfig(D).interfaces.find((i) => i.interfaceNumber === n);
    if (iface === undefined) {
      throw dom('NotFoundError', 'The interface number provided is not supported by the device in its current configuration.');
    }
    return iface;
  }
  // The endpoint among those of the claimed interfaces' selected alternate settings, else the page-visible errors.
  function findEndpoint(D, direction, number) {
    if (number === 0 || number >= 16) throw dom('IndexSizeError', 'The specified endpoint number is out of range.');
    for (const [n, setting] of D.claimed) {
      const iface = currentConfig(D).interfaces.find((i) => i.interfaceNumber === n);
      const alt = iface && iface.alternates.find((a) => a.alternateSetting === setting);
      const endpoint = alt && alt.endpoints.find((e) => e.endpointNumber === number && e.direction === direction);
      if (endpoint) return endpoint;
    }
    throw dom('NotFoundError', 'The specified endpoint is not part of a claimed and selected alternate interface.');
  }
  function ensureTransferable(D) {
    ensureQuiet(D, false);
    ensureOpen(D);
    ensureConfigured(D);
  }
  function packetSizes(value, what) {
    const failed = `Failed to execute '${what}' on 'USBDevice'`;
    if (!isObject(value) || typeof value[Symbol.iterator] !== 'function') {
      throw new TypeErrorC(`${failed}: The provided value cannot be converted to a sequence.`);
    }
    const out = [];
    for (const item of value) out.push(modulo(item, 32));
    return out;
  }
  function controlSetup(setup, what) {
    const failed = `Failed to execute '${what}' on 'USBDevice'`;
    if (!isObject(setup)) throw new TypeErrorC(`${failed}: parameter 1 is not of type 'USBControlTransferParameters'.`);
    for (const key of ['index', 'recipient', 'request', 'requestType', 'value']) {
      if (setup[key] === undefined) throw new TypeErrorC(`${failed}: required member ${key} is undefined.`);
    }
    return {
      index: ushort(setup.index),
      recipient: enumOf(setup.recipient, RECIPIENTS, 'USBRecipient'),
      request: octet(setup.request),
      requestType: enumOf(setup.requestType, REQUEST_TYPES, 'USBRequestType'),
      value: ushort(setup.value),
    };
  }
  // A control transfer needs the device open; to an interface or an endpoint, also a configuration and that interface
  // (the low byte of `index`) or endpoint (its address) claimed.
  function controlChecks(D, s) {
    ensureQuiet(D, false);
    ensureOpen(D);
    if (s.recipient !== 'interface' && s.recipient !== 'endpoint') return;
    ensureConfigured(D);
    const low = s.index & 0xff;
    if (s.recipient === 'interface') {
      findInterface(D, low);
      ensureIdleInterface(D, low);
      if (!D.claimed.has(low)) throw dom('InvalidStateError', 'The interface must be claimed first.');
    } else {
      // The endpoint address: bit 7 is the direction, the low four bits the number (0, the control endpoint, is not one a page may address).
      findEndpoint(D, low & 0x80 ? 'in' : 'out', low & 0x0f || 16);
    }
  }

  // ---- USBConnectionEvent ----------------------------------------------------------------------------------
  const connectionEvents = new WeakMapC();
  class USBConnectionEvent extends EventC {
    constructor(type, init) {
      argc(2, arguments.length, 'USBConnectionEvent');
      if (!isObject(init)) throw new TypeErrorC("Failed to construct 'USBConnectionEvent': parameter 2 is not of type 'USBConnectionEventInit'.");
      if (init.device === undefined || !isObject(init.device) || !devices.has(init.device)) {
        throw new TypeErrorC("Failed to construct 'USBConnectionEvent': required member device is undefined or is not of type 'USBDevice'.");
      }
      super(type, init);
      define(this, Symbol.toStringTag, { value: 'USBConnectionEvent', configurable: true });
      connectionEvents.set(this, init.device);
    }
    get device() { return brand(connectionEvents, this, () => new TypeErrorC("Failed to read the 'device' property from 'USBConnectionEvent': Illegal invocation")); }
  }

  // ---- USB (navigator.usb) ---------------------------------------------------------------------------------
  const usbs = new WeakMapC();
  const dispatch = (target, event) => apply(dispatchEvent, target, [event]);
  // A USBDeviceFilter: the members the page gave, validated as the spec says.
  function convertFilter(filter, what) {
    if (!isObject(filter)) throw new TypeErrorC(`${what}: The provided value is not of type 'USBDeviceFilter'.`);
    const out = {};
    if (filter.vendorId !== undefined) out.vendorId = ushort(filter.vendorId);
    if (filter.productId !== undefined) out.productId = ushort(filter.productId);
    if (filter.classCode !== undefined) out.classCode = octet(filter.classCode);
    if (filter.subclassCode !== undefined) out.subclassCode = octet(filter.subclassCode);
    if (filter.protocolCode !== undefined) out.protocolCode = octet(filter.protocolCode);
    if (filter.serialNumber !== undefined) out.serialNumber = `${filter.serialNumber}`;
    if (out.productId !== undefined && out.vendorId === undefined) throw new TypeErrorC(`${what}: A filter containing a productId must also contain a vendorId.`);
    if (out.subclassCode !== undefined && out.classCode === undefined) throw new TypeErrorC(`${what}: A filter containing a subclassCode must also contain a classCode.`);
    if (out.protocolCode !== undefined && out.subclassCode === undefined) throw new TypeErrorC(`${what}: A filter containing a protocolCode must also contain a subclassCode.`);
    return out;
  }
  function filterList(value, what) {
    if (!isObject(value) || typeof value[Symbol.iterator] !== 'function') {
      throw new TypeErrorC(`${what}: The provided value cannot be converted to a sequence.`);
    }
    const out = [];
    for (const f of value) out.push(f);
    return out;
  }
  function access() {
    if (!native.active()) throw dom('InvalidStateError', 'The document is not fully active.');
    if (!native.allowed(true)) throw dom('SecurityError', 'Access to the feature "usb" is disallowed by permissions policy.');
    if (native.opaqueTop()) throw dom('SecurityError', 'Access to the WebUSB API is denied from a context whose top-level origin is opaque.');
  }

  class USB extends EventTargetC {
    constructor() {
      if (!constructing) throw illegal('USB');
      super();
      define(this, Symbol.toStringTag, { value: 'USB', configurable: true });
    }
    getDevices() {
      try {
        const U = brand(usbs, this, () => new TypeErrorC("Failed to execute 'getDevices' on 'USB': Illegal invocation"));
        return native.whenActivated(() => {
          try {
            access();
            return PromiseC.resolve([...U.known.values()].filter((d) => !devices.get(d).forgotten));
          } catch (e) {
            return PromiseC.reject(e);
          }
        });
      } catch (e) {
        return PromiseC.reject(e);
      }
    }
    requestDevice(options) {
      try {
        const U = brand(usbs, this, () => new TypeErrorC("Failed to execute 'requestDevice' on 'USB': Illegal invocation"));
        const what = "Failed to execute 'requestDevice' on 'USB'";
        if (arguments.length < 1) throw new TypeErrorC(`${what}: 1 argument required, but only 0 present.`);
        if (!isObject(options)) throw new TypeErrorC(`${what}: The provided value is not of type 'USBDeviceRequestOptions'.`);
        if (options.filters === undefined) throw new TypeErrorC(`${what}: required member filters is undefined.`);
        const filters = filterList(options.filters, what);
        const exclusions = options.exclusionFilters === undefined ? undefined : filterList(options.exclusionFilters, what);
        return native.whenActivated(() => {
          try {
            access();
            // "Must be handling a user gesture to show a permission request."
            if (!native.activation()) throw dom('SecurityError', 'Must be handling a user gesture to show a permission request.');
            const converted = filters.map((f) => convertFilter(f, what));
            const convertedExclusions = exclusions === undefined ? [] : exclusions.map((f) => convertFilter(f, what));
            if (exclusions !== undefined && exclusions.length === 0) throw new TypeErrorC(`${what}: exclusionFilters must contain at least one filter if present.`);
            // The chooser is the Testing API's `onrequestdevice`: with none installed, nothing is chosen.
            const answer = choose(U, converted, convertedExclusions);
            return answer.then((id) => {
              const device = id === null ? undefined : U.known.get(id);
              if (device === undefined) throw dom('NotFoundError', 'No device selected.');
              devices.get(device).forgotten = false;
              return device;
            });
          } catch (e) {
            return PromiseC.reject(e);
          }
        });
      } catch (e) {
        return PromiseC.reject(e);
      }
    }
  }
  if (!isWindow) delete USB.prototype.requestDevice; // `[Exposed=Window]`

  // The fake devices of this context's `U` (the consumer side): a device the hub announced becomes a USBDevice here.
  function makeDevice(U, id, info) {
    constructing = true;
    let device;
    try { device = new USBDevice(); } finally { constructing = false; }
    const active = info.configurations.some((c) => c.configurationValue === info.activeConfigurationValue) ? info.activeConfigurationValue : null;
    const D = { id, info, opened: false, config: active, claimed: new MapC(),
      deviceBusy: false, interfaceBusy: new Set(), disconnected: false, forgotten: false, configurations: null };
    devices.set(device, D);
    D.configurations = O.freeze(info.configurations.map((c) => new USBConfiguration(device, c.configurationValue)));
    // This context now has its own connection to the fake device (it is told when the connection goes away).
    if (U.route) native.wrap(U.route, id);
    return device;
  }
  // A device was added: it becomes known, and `connect` fires where the document may use WebUSB.
  function deviceAdded(U, id, info) {
    if (U.known.has(id) || !native.active() || !native.allowed(false)) return;
    const device = makeDevice(U, id, info);
    U.known.set(id, device);
    dispatch(U.usb, new USBConnectionEvent('connect', { device }));
  }
  // The device is gone: closed and disconnected, then `disconnect` fires.
  function deviceRemoved(U, id) {
    const device = U.known.get(id);
    if (device === undefined) return;
    const D = devices.get(device);
    D.disconnected = true;
    closeDevice(D);
    U.known.delete(id);
    if (native.active() && native.allowed(false)) dispatch(U.usb, new USBConnectionEvent('disconnect', { device }));
  }
  // What the hub tells this realm (usb.rs): a device was added or removed by any context of the browser context, or a
  // context that had a USBDevice for a fake device this realm added went away.
  function notice(U, kind, id, json) {
    if (kind === 'added') deviceAdded(U, id, jsonParse(json));
    else if (kind === 'removed') deviceRemoved(U, id);
    else if (kind === 'closed') {
      const fake = U.fakes.get(id);
      if (fake !== undefined && typeof fake.onclose === 'function') {
        try { apply(fake.onclose, fake, []); } catch (e) { reportError(e); }
      }
    }
  }
  // The chooser of `requestDevice` is the Testing API's `onrequestdevice` of this realm: the fake device it answers with
  // (`respondWith`), or null when none is installed or it answers with nothing.
  function choose(U, filters, exclusionFilters) {
    return new PromiseC((resolve) => {
      const test = U.test;
      const handler = test === null ? undefined : test.onrequestdevice;
      if (typeof handler !== 'function') { resolve(null); return; }
      const event = {
        filters, exclusionFilters,
        respondWith: (value) => {
          PromiseC.resolve(value).then((fake) => {
            const id = fakeIds.get(fake);
            resolve(id !== undefined && U.known.has(id) ? id : null);
          }, () => resolve(null));
        },
      };
      try { apply(handler, test, [event]); } catch (_) { resolve(null); }
    });
  }

  // ---- the WebUSB Testing API ------------------------------------------------------------------------------
  const fakeIds = new WeakMapC();
  class FakeUSBDevice {
    constructor() {
      this.onclose = null;
    }
    disconnect() {
      // In a task, so a test never relies on the device being gone at once (and after the task that adds it).
      defer(() => {
        const id = fakeIds.get(this);
        if (id !== undefined) native.remove(U.route, id);
      });
    }
  }
  // A deep copy of a fake device's description, with the strings a USBDevice reports.
  function normalize(init) {
    const info = jsonParse(jsonStringify(init));
    for (const key of ['manufacturerName', 'productName', 'serialNumber']) info[key] = text(info[key]);
    info.configurations = info.configurations || [];
    for (const c of info.configurations) {
      c.configurationName = text(c.configurationName);
      c.interfaces = c.interfaces || [];
      for (const i of c.interfaces) {
        i.alternates = i.alternates || [];
        for (const a of i.alternates) {
          a.interfaceName = text(a.interfaceName);
          a.endpoints = a.endpoints || [];
        }
      }
    }
    return info;
  }

  const tests = new WeakMapC();
  class USBTest {
    constructor() {
      this.onrequestdevice = undefined;
    }
    initialize() {
      const U = brand(tests, this, () => new TypeErrorC('Illegal invocation'));
      // A document that may not use WebUSB (policy, opaque top-level origin) takes no part in the fake devices.
      try { access(); } catch (e) { return PromiseC.reject(e); }
      U.initialized = true;
      // Ready once a task has passed, as the polyfill is (it waits for a `getDevices()` to cross to the backend).
      return new PromiseC((resolve) => defer(resolve));
    }
    // Every context of the browser context sees the devices (the hub, usb.rs), so a context is attached once it has
    // loaded: an iframe's `load` (when its document is not there yet) is what this waits for.
    attachToContext(context) {
      const U = brand(tests, this, () => new TypeErrorC('Illegal invocation'));
      if (!U.initialized) throw new Error('Call initialize() before attachToContext().');
      return new PromiseC((resolve) => {
        let pending = false;
        try {
          if (typeof HTMLIFrameElement === 'function' && context instanceof HTMLIFrameElement) {
            const doc = context.contentDocument;
            pending = doc === null || doc.URL === 'about:blank' ? context.getAttribute('src') !== null && context.getAttribute('src') !== 'about:blank' : doc.readyState !== 'complete';
          }
        } catch (_) { pending = false; /* another origin: it has its document */ }
        if (pending) context.addEventListener('load', () => resolve(), { once: true });
        else defer(resolve);
      });
    }
    addFakeDevice(deviceInit) {
      const U = brand(tests, this, () => new TypeErrorC('Illegal invocation'));
      if (!U.initialized) throw new Error('Call initialize() before addFakeDevice().');
      access();
      const fake = new FakeUSBDevice();
      // In a task, so a test never relies on the device being there at once.
      defer(() => {
        const id = native.add(U.route, jsonStringify(normalize(deviceInit)));
        fakeIds.set(fake, id);
        U.fakes.set(id, fake);
      });
      return fake;
    }
    reset() {
      const U = brand(tests, this, () => new TypeErrorC('Illegal invocation'));
      if (!U.initialized) throw new Error('Call initialize() before reset().');
      return new PromiseC((resolve) => {
        defer(() => { native.removeAll(U.route); resolve(); });
      });
    }
  }

  // ---- event handler attributes and the interface objects' shapes --------------------------------------------
  function handler(proto, type) {
    const handlers = new WeakMapC();
    const name = 'on' + type;
    // An object literal's computed accessors are named `get onconnect` / `set onconnect`, as WebIDL wants.
    const accessors = {
      get [name]() { brand(usbs, this, () => new TypeErrorC('Illegal invocation')); const h = handlers.get(this); return h ? h.value : null; },
      set [name](v) {
        brand(usbs, this, () => new TypeErrorC('Illegal invocation'));
        const old = handlers.get(this);
        if (!isObject(v) || typeof v !== 'function') {
          if (old) { this.removeEventListener(type, old.fn); handlers.delete(this); }
        } else if (old) old.value = v;
        else {
          const entry = { value: v, fn: (e) => apply(entry.value, this, [e]) };
          handlers.set(this, entry);
          this.addEventListener(type, entry.fn);
        }
      },
    };
    const d = getDesc(accessors, name);
    define(proto, name, { get: d.get, set: d.set, enumerable: true, configurable: true });
  }
  handler(USB.prototype, 'connect');
  handler(USB.prototype, 'disconnect');

  const CLASSES = [USB, USBConnectionEvent, USBDevice, USBConfiguration, USBInterface, USBAlternateInterface, USBEndpoint,
    USBInTransferResult, USBOutTransferResult, USBIsochronousInTransferPacket, USBIsochronousInTransferResult,
    USBIsochronousOutTransferPacket, USBIsochronousOutTransferResult];
  for (const C of CLASSES) {
    define(C.prototype, Symbol.toStringTag, { value: C.name, configurable: true });
    for (const k of O.getOwnPropertyNames(C.prototype)) {
      if (k === 'constructor') continue;
      const d = getDesc(C.prototype, k);
      d.enumerable = true;
      define(C.prototype, k, d);
    }
  }
  for (const [C, n] of [[USB, 0], [USBDevice, 0], [USBConnectionEvent, 2], [USBConfiguration, 2], [USBInterface, 2],
    [USBAlternateInterface, 2], [USBEndpoint, 3], [USBInTransferResult, 1], [USBOutTransferResult, 1],
    [USBIsochronousInTransferPacket, 1], [USBIsochronousInTransferResult, 1], [USBIsochronousOutTransferPacket, 1],
    [USBIsochronousOutTransferResult, 1]]) {
    define(C, 'length', { value: n, configurable: true });
  }

  // ---- the realm's navigator.usb ---------------------------------------------------------------------------------
  const U = { usb: null, known: new MapC(), test: null, route: 0, initialized: false, fakes: new MapC() };
  constructing = true;
  try { U.usb = new USB(); } finally { constructing = false; }
  usbs.set(U.usb, U);
  if (native.testApis()) {
    const test = new USBTest();
    tests.set(test, U);
    U.test = test;
    define(U.usb, 'test', { value: test, writable: true, enumerable: true, configurable: true });
    // Join the browser context's fake devices; those there already are this context's devices too (no `connect`).
    U.route = native.register((kind, id, json) => notice(U, kind, id, json));
    for (const [id, info] of jsonParse(native.list(U.route))) {
      if (!U.known.has(id)) U.known.set(id, makeDevice(U, id, info));
    }
  }

  return {
    usb: U.usb, USB, USBConnectionEvent, USBDevice, USBConfiguration, USBInterface, USBAlternateInterface, USBEndpoint,
    USBInTransferResult, USBOutTransferResult, USBIsochronousInTransferPacket, USBIsochronousInTransferResult,
    USBIsochronousOutTransferPacket, USBIsochronousOutTransferResult,
  };
})
