// Media Capture and Streams for one realm: MediaStream, MediaStreamTrack (+ stats, content hint),
// MediaStreamTrackEvent, CanvasCaptureMediaStreamTrack, OverconstrainedError, MediaDeviceInfo,
// InputDeviceInfo, ImageCapture, and what feeds them: `canvas.captureStream()`,
// `HTMLMediaElement.captureStream()` and getUserMedia() over the embedder's fake devices.
//
// Source protocol (what other lanes plug into: `makeTrack(kind, source)`, `trackSource(track)`):
//   source = {
//     kind: 'video' | 'audio',
//     label: string,                       // MediaStreamTrack.label
//     tracks: Set,                         // live track states using it (managed here)
//     capabilities(): object,              // MediaStreamTrack.getCapabilities()
//     settings(): object,                  // the settings a new track starts with
//     select?(norm, track): settings,      // applyConstraints(); throws OverconstrainedError
//     pullFrame?(settings): Promise<ImageBitmap> | null   // video: the current frame
//     pullAudio?(count): Float32Array[] | null            // audio: the next `count` samples per channel
//     frameRate?: number                   // native rate (stats)
//     stop?(): void                        // all tracks ended
//   }
// The track/source relation, constraints, ended/mute events and stats are generic; only the
// device models (devices_ below) are synthetic: a headless browser has no camera or microphone,
// so getUserMedia() rejects NotFoundError unless the embedder started the fake devices
// (`--use-fake-device-for-media-stream`, Chrome's switch), when it gets a test-pattern camera and
// a beeping microphone whose frames and samples are computed here.
// `native.active()` tells whether the realm's document is fully active, `native.fakeDevices()`
// whether the embedder enabled the fake devices, `native.elementKinds(el)` what a media element
// has loaded (bit 0 audio, bit 1 video, bit 2 metadata loaded, bit 3 its video is tainted).
(function (native) {
  'use strict';
  const token = Symbol('pyro');
  const O = Object;
  const PromiseC = Promise;
  const DOMExceptionC = DOMException;
  const TypeErrorC = TypeError;
  const EventC = Event;
  const EventTargetC = EventTarget;
  const MathC = Math;
  const setTimeoutC = setTimeout;
  const SymbolIterator = Symbol.iterator;
  const apply = Reflect.apply;
  // (A page may have removed or replaced the global before this module is first used.)
  const queueMicrotaskC = typeof queueMicrotask === 'function' ? queueMicrotask : (f) => { PromiseC.resolve().then(f); };
  const perfNow = () => native.now();
  const resolve = (v) => PromiseC.resolve(v);
  const reject = (e) => PromiseC.reject(e);
  const task = (f) => {
    setTimeoutC(f, 0);
  };
  const illegal = (name) => new TypeErrorC(`Failed to construct '${name}': Illegal constructor`);
  const invocation = (what, cls) => new TypeErrorC(`Failed to execute '${what}' on '${cls}': Illegal invocation`);

  // IDL members are enumerable.
  const idl = (cls, tag) => {
    for (const k of O.getOwnPropertyNames(cls.prototype)) {
      if (k === 'constructor') continue;
      const d = O.getOwnPropertyDescriptor(cls.prototype, k);
      d.enumerable = true;
      O.defineProperty(cls.prototype, k, d);
    }
    O.defineProperty(cls.prototype, Symbol.toStringTag, { value: tag, configurable: true });
  };
  // `onfoo` event handler attributes: one listener per object, added when the first function is set.
  const handlerState = new WeakMap();
  const handler = (cls, type, check) => {
    const name = 'on' + type;
    const getter = function () {
      check(this);
      const h = handlerState.get(this);
      return (h && h[type] && h[type].cb) || null;
    };
    const setter = function (f) {
      check(this);
      let all = handlerState.get(this);
      if (!all) handlerState.set(this, (all = {}));
      const rec = all[type] || (all[type] = { cb: null, added: false });
      rec.cb = typeof f === 'function' || (f !== null && typeof f === 'object') ? f : null;
      if (rec.cb && !rec.added) {
        rec.added = true;
        const self = this;
        this.addEventListener(type, function (e) {
          const cb = rec.cb;
          if (typeof cb === 'function') return cb.call(self, e);
          return undefined;
        });
      }
    };
    O.defineProperty(getter, 'name', { value: 'get ' + name, configurable: true });
    O.defineProperty(setter, 'name', { value: 'set ' + name, configurable: true });
    O.defineProperty(cls.prototype, name, { configurable: true, enumerable: true, get: getter, set: setter });
  };

  const uuid = () => {
    const hex = '0123456789abcdef';
    let s = '';
    for (let i = 0; i < 36; i++) {
      if (i === 8 || i === 13 || i === 18 || i === 23) s += '-';
      else if (i === 14) s += '4';
      else if (i === 19) s += hex[8 + ((MathC.random() * 4) | 0)];
      else s += hex[(MathC.random() * 16) | 0];
    }
    return s;
  };
  const hex64 = (text) => {
    // A stable 64-hex-digit identifier (what Chrome's hashed device ids look like).
    let out = '';
    let h = 2166136261;
    for (let round = 0; round < 8; round++) {
      const s = round + ':' + text;
      for (let i = 0; i < s.length; i++) {
        h ^= s.charCodeAt(i);
        h = MathC.imul(h, 16777619) >>> 0;
      }
      out += (h >>> 0).toString(16).padStart(8, '0');
    }
    return out;
  };

  // ---- OverconstrainedError -------------------------------------------------------------------
  const constraintOf = new WeakMap();
  class OverconstrainedError extends DOMExceptionC {
    constructor(constraint, message = '') {
      if (arguments.length === 0) throw new TypeErrorC("Failed to construct 'OverconstrainedError': 1 argument required, but only 0 present.");
      super(String(message), 'OverconstrainedError');
      constraintOf.set(this, String(constraint));
    }
    get constraint() {
      if (!constraintOf.has(this)) throw invocation('constraint', 'OverconstrainedError');
      return constraintOf.get(this);
    }
  }
  idl(OverconstrainedError, 'OverconstrainedError');
  const overconstrained = (name, message) => new OverconstrainedError(name, message || 'Constraint could not be satisfied.');

  // ---- Constraints ----------------------------------------------------------------------------
  const NUM = 1;
  const ULONG = 2;
  const STR = 3;
  const BOOL = 4;
  const BOOLSTR = 5;
  const ANY = 6;
  const VIDEO_PROPS = {
    width: ULONG, height: ULONG, aspectRatio: NUM, frameRate: NUM, facingMode: STR, resizeMode: STR,
    deviceId: STR, groupId: STR,
    whiteBalanceMode: STR, exposureMode: STR, focusMode: STR, pointsOfInterest: ANY,
    exposureCompensation: NUM, exposureTime: NUM, colorTemperature: NUM, iso: NUM, brightness: NUM,
    contrast: NUM, saturation: NUM, sharpness: NUM, focusDistance: NUM, pan: NUM, tilt: NUM, zoom: NUM, torch: BOOL,
    backgroundBlur: BOOL, backgroundSegmentationMask: BOOL, eyeGazeCorrection: BOOL, faceFraming: BOOL,
  };
  const AUDIO_PROPS = {
    sampleRate: ULONG, sampleSize: ULONG, echoCancellation: BOOLSTR, autoGainControl: BOOL, noiseSuppression: BOOL,
    voiceIsolation: BOOL, latency: NUM, channelCount: ULONG, deviceId: STR, groupId: STR,
  };
  // What a display capture track can be constrained by (Screen Capture's MediaTrackConstraintSet members).
  const DISPLAY_PROPS = {
    width: ULONG, height: ULONG, aspectRatio: NUM, frameRate: NUM, resizeMode: STR, deviceId: STR, groupId: STR,
    displaySurface: STR, logicalSurface: BOOL, cursor: STR,
  };
  // Names getSupportedConstraints() reports (the audio and video ones, and Image Capture's).
  const SUPPORTED = [
    'width', 'height', 'aspectRatio', 'frameRate', 'facingMode', 'resizeMode', 'sampleRate', 'sampleSize',
    'echoCancellation', 'autoGainControl', 'noiseSuppression', 'voiceIsolation', 'latency', 'channelCount',
    'deviceId', 'groupId', 'whiteBalanceMode', 'exposureMode', 'focusMode', 'pointsOfInterest',
    'exposureCompensation', 'exposureTime', 'colorTemperature', 'iso', 'brightness', 'contrast', 'saturation',
    'sharpness', 'focusDistance', 'pan', 'tilt', 'zoom', 'torch',
    'backgroundBlur', 'backgroundSegmentationMask', 'eyeGazeCorrection', 'faceFraming',
    // Screen Capture's partial MediaTrackSupportedConstraints.
    'displaySurface', 'logicalSurface', 'cursor', 'restrictOwnAudio', 'suppressLocalAudioPlayback',
  ];
  const ECHO_MODES = ['all', 'remote-only'];
  const isObj = (v) => v !== null && (typeof v === 'object' || typeof v === 'function');
  const toNum = (v, name) => {
    const n = +v;
    if (!(MathC.abs(n) < Infinity)) throw new TypeErrorC(`The provided double value for '${name}' is non-finite.`);
    return n;
  };
  const toULong = (v) => {
    const n = +v;
    if (n !== n) return 0;
    return MathC.min(MathC.max(MathC.round(n), 0), 4294967295);
  };
  const toStrs = (v) => {
    if (v === undefined) return undefined;
    if (isObj(v) && typeof v[Symbol.iterator] === 'function') return Array.from(v, String);
    return [String(v)];
  };
  const parseValue = (v, type, name) => {
    const conv = type === ULONG ? toULong : (x) => toNum(x, name);
    switch (type) {
      case NUM:
      case ULONG: {
        if (!isObj(v)) return { ideal: conv(v) };
        const o = {};
        for (const k of ['exact', 'ideal', 'min', 'max']) if (v[k] !== undefined) o[k] = conv(v[k]);
        return o;
      }
      case STR: {
        if (!isObj(v) || typeof v[Symbol.iterator] === 'function') return { ideal: toStrs(v) };
        const o = {};
        const e = toStrs(v.exact);
        const i = toStrs(v.ideal);
        if (e !== undefined) o.exact = e;
        if (i !== undefined) o.ideal = i;
        return o;
      }
      case BOOL: {
        if (!isObj(v)) return { ideal: !!v };
        const o = {};
        if (v.exact !== undefined) o.exact = !!v.exact;
        if (v.ideal !== undefined) o.ideal = !!v.ideal;
        return o;
      }
      case BOOLSTR: {
        const one = (x) => {
          if (typeof x === 'string') {
            if (!ECHO_MODES.includes(x)) {
              throw new TypeErrorC(`The provided value '${x}' is not a valid enum value of type EchoCancellationModeEnum.`);
            }
            return x;
          }
          return !!x;
        };
        if (!isObj(v)) return { ideal: one(v) };
        const o = {};
        if (v.exact !== undefined) o.exact = one(v.exact);
        if (v.ideal !== undefined) o.ideal = one(v.ideal);
        return o;
      }
      default:
        return isObj(v) ? { ideal: v } : { ideal: v };
    }
  };
  // A MediaTrackConstraints dictionary as {set: {name: parsed}, advanced: [{name: parsed}]} for `kind`.
  const parseSet = (dict, props) => {
    const set = {};
    for (const name of O.keys(props)) {
      const v = dict[name];
      if (v !== undefined) set[name] = parseValue(v, props[name], name);
    }
    return set;
  };
  const parseConstraints = (dict, kind, propsOverride) => {
    if (dict === undefined || dict === null) dict = {};
    if (!isObj(dict)) throw new TypeErrorC("Failed to execute 'applyConstraints' on 'MediaStreamTrack': The provided value is not of type 'MediaTrackConstraints'.");
    const props = propsOverride || (kind === 'video' ? VIDEO_PROPS : AUDIO_PROPS);
    const out = { set: parseSet(dict, props), advanced: [] };
    const adv = dict.advanced;
    if (adv !== undefined) {
      if (!isObj(adv) || typeof adv[Symbol.iterator] !== 'function') {
        throw new TypeErrorC("The provided value cannot be converted to a sequence.");
      }
      for (const a of adv) {
        if (!isObj(a)) throw new TypeErrorC('The provided value is not of type MediaTrackConstraintSet.');
        out.advanced.push(parseSet(a, props));
      }
    }
    return out;
  };
  const hasHard = (c) => c.exact !== undefined || c.min !== undefined || c.max !== undefined;
  // A copy of the dictionary as getConstraints() reports it.
  const copyConstraints = (v) => {
    if (Array.isArray(v)) return v.map(copyConstraints);
    if (isObj(v)) {
      const o = {};
      for (const k of O.keys(v)) if (v[k] !== undefined) o[k] = copyConstraints(v[k]);
      return o;
    }
    return v;
  };
  const checkLongStrings = (set) => {
    for (const name of O.keys(set)) {
      const c = set[name];
      for (const list of [c.exact, c.ideal]) {
        if (list && list.some && list.some((s) => typeof s === 'string' && s.length > 500)) {
          throw overconstrained(name, 'Constraint string is too long.');
        }
      }
    }
  };
  // Picks a number inside [lo, hi] for constraint `c`: null when the hard bounds exclude every value.
  const pickNum = (c, lo, hi, int, preferred) => {
    let a = lo;
    let b = hi;
    if (c.exact !== undefined) {
      if (c.exact < a || c.exact > b) return null;
      a = b = c.exact;
    }
    if (c.min !== undefined) a = MathC.max(a, c.min);
    if (c.max !== undefined) b = MathC.min(b, c.max);
    if (int) {
      a = MathC.ceil(a);
      b = MathC.floor(b);
    }
    if (!(a <= b)) return null;
    const target = c.ideal !== undefined ? c.ideal : preferred;
    const v = target === undefined ? b : MathC.min(MathC.max(target, a), b);
    return int ? MathC.round(v) : v;
  };
  const distance = (v, ideal) => (ideal === undefined ? 0 : Math.abs(v - ideal) / MathC.max(MathC.abs(v), MathC.abs(ideal), 1e-9));
  const strOk = (c, value) => {
    if (c.exact !== undefined && !c.exact.includes(value)) return false;
    return true;
  };
  const strDistance = (c, value) => (c.ideal === undefined || c.ideal.includes(value) ? 0 : 1);
  // Chooses a boolean/echo value from `allowed` (the device's capability list); null when `exact` is out.
  const pickBool = (c, allowed, dflt) => {
    if (c.exact !== undefined) return allowed.includes(c.exact) ? c.exact : null;
    if (c.ideal !== undefined && allowed.includes(c.ideal)) return c.ideal;
    return dflt;
  };
  // Intersects two parsed sets (an advanced set is all hard, its `ideal`s dropped).
  const hardify = (set) => {
    const out = {};
    for (const name of O.keys(set)) {
      const c = set[name];
      const h = {};
      for (const k of ['exact', 'min', 'max']) if (c[k] !== undefined) h[k] = c[k];
      if (O.keys(h).length) out[name] = h;
    }
    return out;
  };
  const merge = (a, b) => {
    const out = {};
    for (const name of new Set([...O.keys(a), ...O.keys(b)])) {
      const x = a[name] || {};
      const y = b[name] || {};
      const m = O.assign({}, x);
      if (y.exact !== undefined) {
        if (m.exact === undefined) m.exact = y.exact;
        else if (Array.isArray(m.exact)) m.exact = m.exact.filter((s) => y.exact.includes(s));
        else if (m.exact !== y.exact) m.exact = NaN;
      }
      if (y.min !== undefined) m.min = m.min === undefined ? y.min : MathC.max(m.min, y.min);
      if (y.max !== undefined) m.max = m.max === undefined ? y.max : MathC.min(m.max, y.max);
      out[name] = m;
    }
    return out;
  };

  // ---- Device models (synthetic) --------------------------------------------------------------
  // Chrome's fake video capture device offers these native formats at 20 frames per second.
  const FORMATS = [[96, 96], [320, 240], [640, 480], [1280, 720], [1920, 1080], [3840, 2160]];
  const NATIVE_FPS = 20;
  const AUDIO_RATE = 48000;
  const devices_ = () => [
    { kind: 'audioinput', id: 'default', label: 'Default - Fake Audio Input', group: 'fake_group_audio_0' },
    { kind: 'audioinput', id: 'fake_audio_input_1', label: 'Fake Audio Input 1', group: 'fake_group_audio_1' },
    { kind: 'audioinput', id: 'fake_audio_input_2', label: 'Fake Audio Input 2', group: 'fake_group_audio_2' },
    { kind: 'videoinput', id: 'fake_device_0', label: 'fake_device_0', group: 'fake_group_video_0', facing: 'user' },
    { kind: 'videoinput', id: 'fake_device_1', label: 'fake_device_1', group: 'fake_group_video_1', facing: 'environment' },
    { kind: 'audiooutput', id: 'default', label: 'Default - Fake Audio Output', group: 'fake_group_audio_0' },
    { kind: 'audiooutput', id: 'fake_audio_output_1', label: 'Fake Audio Output 1', group: 'fake_group_audio_1' },
  ];
  const docSalt = Math.random().toString(36).slice(2) + ':' + Math.random().toString(36).slice(2);
  const deviceId = (d) => hex64('id:' + native.deviceSalt() + ':' + d.kind + ':' + d.id);
  const groupId = (d) => hex64('group:' + docSalt + ':' + d.group);
  const videoCapabilities = (d) => ({
    width: { min: 1, max: 3840 },
    height: { min: 1, max: 2160 },
    aspectRatio: { min: 1 / 2160, max: 3840 },
    frameRate: { min: 1, max: NATIVE_FPS },
    facingMode: [d.facing],
    resizeMode: ['none', 'crop-and-scale'],
    deviceId: deviceId(d),
    groupId: groupId(d),
    backgroundBlur: [false, true],
    backgroundSegmentationMask: [false, true],
    eyeGazeCorrection: [false, true],
    faceFraming: [false, true],
  });
  const audioCapabilities = (d) => ({
    sampleRate: { min: AUDIO_RATE, max: AUDIO_RATE },
    sampleSize: { min: 16, max: 16 },
    echoCancellation: [true, false, 'all', 'remote-only'],
    autoGainControl: [true, false],
    noiseSuppression: [true, false],
    voiceIsolation: [false],
    latency: { min: 0.01, max: 0.01 },
    channelCount: { min: 1, max: 2 },
    deviceId: deviceId(d),
    groupId: groupId(d),
  });
  // Properties a device does not have at all: a hard constraint on them cannot be met.
  const VIDEO_CAP_NAMES = [
    'width', 'height', 'aspectRatio', 'frameRate', 'facingMode', 'resizeMode', 'deviceId', 'groupId',
    'backgroundBlur', 'backgroundSegmentationMask', 'eyeGazeCorrection', 'faceFraming',
  ];
  const AUDIO_CAP_NAMES = ['sampleRate', 'sampleSize', 'echoCancellation', 'autoGainControl', 'noiseSuppression', 'voiceIsolation', 'latency', 'channelCount', 'deviceId', 'groupId'];
  // The numeric part of a video candidate (device, native format, resize mode) against a parsed set.
  const evalVideo = (cand, set) => {
    const [fw, fh] = cand.format;
    const crop = cand.mode === 'crop-and-scale';
    const cw = set.width;
    const ch = set.height;
    let w;
    let h;
    let fit = 0;
    if (!crop) {
      w = fw;
      h = fh;
      if (cw && pickNum(cw, w, w, true, w) === null) return { fail: 'width' };
      if (ch && pickNum(ch, h, h, true, h) === null) return { fail: 'height' };
    } else {
      if (cw) {
        w = pickNum(cw, 1, fw, true, undefined);
        if (w === null) return { fail: 'width' };
      }
      if (ch) {
        h = pickNum(ch, 1, fh, true, undefined);
        if (h === null) return { fail: 'height' };
      }
      // A dimension nobody constrained follows the other one at the native aspect ratio.
      if (w === undefined && h === undefined) {
        w = fw;
        h = fh;
      } else if (w === undefined) {
        w = MathC.min(fw, MathC.max(1, MathC.round((h * fw) / fh)));
      } else if (h === undefined) {
        h = MathC.min(fh, MathC.max(1, MathC.round((w * fh) / fw)));
      }
    }
    if (cw) fit += distance(w, cw.ideal);
    if (ch) fit += distance(h, ch.ideal);
    const ar = set.aspectRatio;
    if (ar) {
      const lo = crop ? 1 / fh : fw / fh;
      const hi = crop ? fw : fw / fh;
      const v = pickNum(ar, lo, hi, false, undefined);
      if (v === null) return { fail: 'aspectRatio' };
      // Cropping lets the output follow the asked ratio when no dimension was pinned.
      if (crop && !cw && !ch) {
        const target = MathC.min(MathC.max(ar.ideal !== undefined ? ar.ideal : fw / fh, lo), hi);
        w = target >= 1 ? fw : MathC.max(1, MathC.round(fh * target));
        h = target >= 1 ? MathC.max(1, MathC.round(fw / target)) : fh;
        h = MathC.min(h, fh);
      }
      const got = w / h;
      if ((ar.min !== undefined && got < ar.min - 1e-3) || (ar.max !== undefined && got > ar.max + 1e-3) ||
          (ar.exact !== undefined && MathC.abs(got - ar.exact) > 1e-3)) {
        return { fail: 'aspectRatio' };
      }
      fit += distance(got, ar.ideal);
    }
    let frameRate = NATIVE_FPS;
    const fr = set.frameRate;
    if (fr) {
      const v = pickNum(fr, 1, NATIVE_FPS, false, NATIVE_FPS);
      if (v === null) return { fail: 'frameRate' };
      frameRate = v;
      fit += distance(v, fr.ideal);
    }
    const ext = {};
    for (const name of ['backgroundBlur', 'backgroundSegmentationMask', 'eyeGazeCorrection', 'faceFraming']) {
      const c = set[name];
      if (c) {
        const v = pickBool(c, [false, true], false);
        if (v === null) return { fail: name };
        ext[name] = v;
        if (c.ideal !== undefined && c.ideal !== v) fit += 1;
      } else {
        ext[name] = false;
      }
    }
    return { w, h, frameRate, fit, ext };
  };
  const evalAudio = (cand, set) => {
    const d = cand.device;
    const out = { sampleRate: AUDIO_RATE, sampleSize: 16, echoCancellation: true, autoGainControl: true, noiseSuppression: true, voiceIsolation: false, latency: 0.01, channelCount: 1 };
    let fit = 0;
    const caps = audioCapabilities(d);
    for (const name of ['sampleRate', 'sampleSize', 'latency', 'channelCount']) {
      const c = set[name];
      if (!c) continue;
      const cap = caps[name];
      const v = pickNum(c, cap.min, cap.max, name !== 'latency', out[name]);
      if (v === null) return { fail: name };
      out[name] = v;
      fit += distance(v, c.ideal);
    }
    for (const name of ['echoCancellation', 'autoGainControl', 'noiseSuppression', 'voiceIsolation']) {
      const c = set[name];
      if (!c) continue;
      const v = pickBool(c, caps[name], out[name]);
      if (v === null) return { fail: name };
      out[name] = v;
      if (c.ideal !== undefined && c.ideal !== v) fit += 1;
    }
    return { settings: out, fit };
  };
  const NUMERIC_VIDEO = ['width', 'height', 'aspectRatio', 'frameRate'];
  const NUMERIC_AUDIO = ['sampleRate', 'sampleSize', 'echoCancellation', 'autoGainControl', 'noiseSuppression', 'voiceIsolation', 'latency', 'channelCount'];
  // The selection of the Media Capture spec (SelectSettings), over the candidates of `kind`.
  // Throws OverconstrainedError naming the constraint that emptied the candidate set.
  const selectSettings = (kind, candidates, norm) => {
    const props = kind === 'video' ? VIDEO_PROPS : AUDIO_PROPS;
    const capNames = kind === 'video' ? VIDEO_CAP_NAMES : AUDIO_CAP_NAMES;
    const supported = (name) => SUPPORTED.includes(name);
    checkLongStrings(norm.set);
    // 1. A hard constraint on a supported property the devices lack (torch, zoom, ...).
    for (const name of O.keys(norm.set)) {
      if (!supported(name) || capNames.includes(name)) continue;
      const c = norm.set[name];
      if (hasHard(c)) throw overconstrained(name);
    }
    let cands = candidates;
    // 2. Discrete properties, in a fixed order.
    const discrete = kind === 'video' ? ['deviceId', 'groupId', 'facingMode', 'resizeMode'] : ['deviceId', 'groupId'];
    for (const name of discrete) {
      const c = norm.set[name];
      if (!c) continue;
      const value = (cand) => {
        switch (name) {
          case 'deviceId': return deviceId(cand.device);
          case 'groupId': return groupId(cand.device);
          case 'facingMode': return cand.device.facing;
          default: return cand.mode;
        }
      };
      const kept = cands.filter((cand) => strOk(c, value(cand)));
      if (kept.length === 0) throw overconstrained(name);
      cands = kept;
    }
    // 3. The numeric and boolean properties, jointly per candidate.
    const evaluate = kind === 'video' ? evalVideo : evalAudio;
    const evalSet = (cand, set) => evaluate(cand, set);
    let scored = [];
    let firstFail = null;
    for (const cand of cands) {
      const r = evalSet(cand, norm.set);
      if (r.fail) {
        if (firstFail === null) firstFail = r.fail;
      } else {
        scored.push({ cand, r });
      }
    }
    if (scored.length === 0) throw overconstrained(firstFail || (kind === 'video' ? NUMERIC_VIDEO : NUMERIC_AUDIO)[0]);
    // 4. Advanced sets: each narrows the candidates when some candidate satisfies it.
    let basis = norm.set;
    for (const adv of norm.advanced) {
      const hard = hardify(adv);
      const merged = merge(basis, hard);
      const kept = [];
      for (const { cand } of scored) {
        const keepDiscrete = discrete.every((name) => {
          const c = adv[name];
          if (!c || c.exact === undefined) return true;
          const value = name === 'deviceId' ? deviceId(cand.device) : name === 'groupId' ? groupId(cand.device) : name === 'facingMode' ? cand.device.facing : cand.mode;
          return c.exact.includes(value);
        });
        if (!keepDiscrete) continue;
        const r = evalSet(cand, merged);
        if (!r.fail) kept.push({ cand, r });
      }
      if (kept.length) {
        scored = kept;
        basis = merged;
      }
    }
    // 5. The fittest candidate; ties go to the native resize mode and the device order.
    let best = null;
    for (const entry of scored) {
      const { cand, r } = entry;
      let fit = r.fit;
      if (kind === 'video') {
        const [fw, fh] = cand.format;
        for (const name of ['deviceId', 'facingMode', 'resizeMode']) {
          const c = norm.set[name];
          if (c) fit += strDistance(c, name === 'deviceId' ? deviceId(cand.device) : name === 'facingMode' ? cand.device.facing : cand.mode);
        }
        // Default ideal: 640x480, so an unconstrained request opens that format.
        fit += 1e-3 * (MathC.abs(fw - 640) / 640 + MathC.abs(fh - 480) / 480) + (cand.mode === 'none' ? 0 : 1e-5);
      } else {
        const c = norm.set.deviceId;
        if (c) fit += strDistance(c, deviceId(cand.device));
      }
      if (best === null || fit < best.fit - 1e-12) best = { cand, r, fit };
    }
    const { cand, r } = best;
    return { cand, r };
  };
  const videoSettingsOf = (cand, r) => O.assign({
    deviceId: deviceId(cand.device),
    groupId: groupId(cand.device),
    width: r.w,
    height: r.h,
    aspectRatio: r.w / r.h,
    frameRate: r.frameRate,
    facingMode: cand.device.facing,
    resizeMode: cand.mode,
  }, r.ext || { backgroundBlur: false, backgroundSegmentationMask: false, eyeGazeCorrection: false, faceFraming: false });
  const audioSettingsOf = (cand, r) => O.assign({ deviceId: deviceId(cand.device), groupId: groupId(cand.device) }, r.settings);
  const videoCandidates = (devs) => {
    const out = [];
    for (const device of devs) {
      for (const format of FORMATS) {
        for (const mode of ['none', 'crop-and-scale']) out.push({ device, format, mode });
      }
    }
    return out;
  };

  // ---- Track state ----------------------------------------------------------------------------
  const tracks = new WeakMap(); // MediaStreamTrack -> state
  const streams = new WeakMap(); // MediaStream -> {id, tracks: []}
  const trackOf = (t, what) => {
    const st = tracks.get(t);
    if (!st) throw invocation(what, 'MediaStreamTrack');
    return st;
  };
  const isTrack = (v) => isObj(v) && tracks.has(v);
  const isStream = (v) => isObj(v) && streams.has(v);

  const activeMs = (st, now) => st.activeMs + (st.since === null ? 0 : now - st.since);
  const flushStats = (st) => {
    const now = perfNow();
    if (st.since !== null) {
      st.activeMs += now - st.since;
      st.since = null;
    }
  };
  const resumeStats = (st) => {
    if (st.since === null && st.readyState === 'live' && st.enabled && !st.muted) st.since = perfNow();
  };
  const fire = (target, event) => {
    task(() => target.dispatchEvent(event));
  };
  const setMuted = (st, muted) => {
    if (st.muted === muted || st.readyState !== 'live') return;
    st.muted = muted;
    if (muted) flushStats(st);
    else resumeStats(st);
    fire(st.object, new EventC(muted ? 'mute' : 'unmute'));
  };
  const subscribeTrack = (st) => {
    const source = st.source;
    if (!source.sharedId || st.subId || st.readyState !== 'live') return;
    st.subId = native.subscribeSource(source.sharedId, (ev) => {
      if (ev === null) endTrack(st, false);
      else setMuted(st, !!ev);
    }, true);
  };
  const unsubscribeTrack = (st) => {
    if (st.subId && st.source.sharedId) {
      const subId = st.subId;
      st.subId = 0;
      native.unsubscribeSource(st.source.sharedId, subId, true);
    }
  };
  const pushSharedFrame = (source, bitmap) => {
    if (!source.sharedId || !bitmap || !bitmap.width || !bitmap.height) return;
    try {
      const data = toRGBA(bitmap);
      if (data) native.setSourceFrame(source.sharedId, data.width, data.height, new Uint8Array(data.data.buffer, data.data.byteOffset, data.data.byteLength));
    } catch (e) {
      /* ignore */
    }
  };
  const ensureSharedSource = (source, st) => {
    if (source.sharedId) return source.sharedId;
    const sSettings = (source.settings ? source.settings() : null) || (st && st.settings) || {};
    const w = sSettings.width || 640;
    const h = sSettings.height || 480;
    const muted = !!(source.muted || (st && st.muted));
    const ended = source.tracks.size === 0 && st && st.readyState === 'ended';
    source.sharedId = native.createSharedSource(w, h, muted, ended);
    for (const tr of source.tracks) subscribeTrack(tr);
    if (source.log && source.log.length) {
      pushSharedFrame(source, source.log[source.log.length - 1].bitmap);
    } else if (source.kind === 'video' && !source.log && source.pullFrame && !source.sharedPump) {
      const pullAndPush = () => {
        if (!source.sharedId) return;
        let p = null;
        try {
          p = source.pullFrame(source.settings ? source.settings() : sSettings, st);
        } catch (e) {
          p = null;
        }
        if (!p) return;
        PromiseC.resolve(p).then((bmp) => {
          if (!bmp) return;
          try {
            pushSharedFrame(source, bmp);
          } finally {
            if (bmp.close) bmp.close();
          }
        }, () => {});
      };
      pullAndPush();
      source.sharedPump = setInterval(() => {
        if (!source.sharedId || source.tracks.size === 0) {
          clearInterval(source.sharedPump);
          source.sharedPump = 0;
          return;
        }
        pullAndPush();
      }, 30);
    }
    return source.sharedId;
  };
  const endTrack = (st, byUser) => {
    if (st.readyState === 'ended') return;
    flushStats(st);
    st.readyState = 'ended';
    if (native.noteTrack) native.noteTrack(-1);
    const source = st.source;
    source.tracks.delete(st);
    unsubscribeTrack(st);
    if (!source.sharedId && source.tracks.size === 0 && typeof source.stop === 'function') source.stop();
    if (!byUser) fire(st.object, new EventC('ended'));
    // Processors reading the track close their streams.
    if (st.watchers) for (const f of st.watchers.splice(0)) f();
    checkElementStreams();
  };

  class MediaStreamTrackEvent extends EventC {
    constructor(type, init) {
      if (arguments.length < 2) throw new TypeErrorC(`Failed to construct 'MediaStreamTrackEvent': 2 arguments required, but only ${arguments.length} present.`);
      if (!isObj(init)) throw new TypeErrorC("Failed to construct 'MediaStreamTrackEvent': The provided value is not of type 'MediaStreamTrackEventInit'.");
      super(type, init);
      const track = init.track;
      if (!isTrack(track)) throw new TypeErrorC("Failed to construct 'MediaStreamTrackEvent': Failed to read the 'track' property from 'MediaStreamTrackEventInit': Required member is undefined.");
      eventTracks.set(this, track);
    }
    get track() {
      if (!eventTracks.has(this)) throw invocation('track', 'MediaStreamTrackEvent');
      return eventTracks.get(this);
    }
  }
  const eventTracks = new WeakMap();
  idl(MediaStreamTrackEvent, 'MediaStreamTrackEvent');

  const CONTENT_HINTS = { audio: ['', 'speech', 'speech-recognition', 'music'], video: ['', 'motion', 'detail', 'text'] };

  // Stats are computed from the track's active time when read, once per task (a microtask ends the
  // snapshot, so a task that spins sees them unchanged while an awaiting loop sees them advance).
  const statsObjects = new WeakMap();
  class MediaStreamTrackVideoStats {
    constructor(t) {
      if (t !== token) throw illegal('MediaStreamTrackVideoStats');
    }
    get deliveredFrames() { return snapshot(this, 'deliveredFrames').deliveredFrames; }
    get discardedFrames() { return snapshot(this, 'discardedFrames').discardedFrames; }
    get totalFrames() { return snapshot(this, 'totalFrames').totalFrames; }
    toJSON() {
      const s = snapshot(this, 'toJSON');
      return { deliveredFrames: s.deliveredFrames, discardedFrames: s.discardedFrames, totalFrames: s.totalFrames };
    }
  }
  class MediaStreamTrackAudioStats {
    constructor(t) {
      if (t !== token) throw illegal('MediaStreamTrackAudioStats');
    }
    get deliveredFrames() { return snapshot(this, 'deliveredFrames').deliveredFrames; }
    get deliveredFramesDuration() { return snapshot(this, 'deliveredFramesDuration').deliveredFramesDuration; }
    get totalFrames() { return snapshot(this, 'totalFrames').totalFrames; }
    get totalFramesDuration() { return snapshot(this, 'totalFramesDuration').totalFramesDuration; }
    get latency() { return snapshot(this, 'latency').latency; }
    get averageLatency() { return snapshot(this, 'averageLatency').averageLatency; }
    get minimumLatency() { return snapshot(this, 'minimumLatency').minimumLatency; }
    get maximumLatency() { return snapshot(this, 'maximumLatency').maximumLatency; }
    resetLatency() {
      const rec = statsObjects.get(this);
      if (!rec) throw invocation('resetLatency', 'MediaStreamTrackAudioStats');
      const s = snapshot(this, 'resetLatency');
      rec.latencies = { sum: s.latency, count: 1, min: s.latency, max: s.latency };
      rec.snap = null;
    }
    toJSON() {
      const s = snapshot(this, 'toJSON');
      const o = {};
      for (const k of ['deliveredFrames', 'deliveredFramesDuration', 'totalFrames', 'totalFramesDuration', 'latency', 'averageLatency', 'minimumLatency', 'maximumLatency']) o[k] = s[k];
      return o;
    }
  }
  const AUDIO_PACKET_MS = 10;
  const snapshot = (obj, what) => {
    const rec = statsObjects.get(obj);
    if (!rec) throw invocation(what, 'MediaStreamTrackStats');
    if (rec.snap) return rec.snap;
    const st = rec.st;
    const ms = activeMs(st, perfNow());
    let snap;
    if (st.kind === 'video') {
      const native = (st.source.frameRate || NATIVE_FPS);
      const applied = Math.min(st.settings.frameRate || native, native);
      const total = MathC.floor((ms / 1000) * native);
      const delivered = MathC.min(total, MathC.floor((ms / 1000) * applied));
      snap = { totalFrames: total, deliveredFrames: delivered, discardedFrames: total - delivered };
    } else {
      const total = MathC.floor(ms / AUDIO_PACKET_MS);
      const latency = (st.source.latencyMs !== undefined ? st.source.latencyMs : 10);
      const l = rec.latencies;
      if (l.count === 0) {
        l.sum = latency;
        l.count = 1;
        l.min = latency;
        l.max = latency;
      }
      snap = {
        totalFrames: total, deliveredFrames: total,
        totalFramesDuration: total * AUDIO_PACKET_MS, deliveredFramesDuration: total * AUDIO_PACKET_MS,
        latency, averageLatency: l.sum / l.count, minimumLatency: MathC.min(l.min, latency), maximumLatency: MathC.max(l.max, latency),
      };
    }
    rec.snap = snap;
    queueMicrotaskC(() => {
      rec.snap = null;
    });
    return snap;
  };
  idl(MediaStreamTrackVideoStats, 'MediaStreamTrackVideoStats');
  idl(MediaStreamTrackAudioStats, 'MediaStreamTrackAudioStats');

  const trackCheck = (t) => {
    if (!tracks.has(t)) throw new TypeErrorC('Illegal invocation');
  };

  class MediaStreamTrack extends EventTargetC {
    // (No declared parameters: the interface object's length is 0, as for an interface without a constructor.)
    constructor(...args) {
      if (args[0] !== token) throw illegal('MediaStreamTrack');
      super();
    }
    get kind() { return trackOf(this, 'kind').kind; }
    get id() { return trackOf(this, 'id').id; }
    get label() { return trackOf(this, 'label').label; }
    get enabled() { return trackOf(this, 'enabled').enabled; }
    set enabled(v) {
      const st = trackOf(this, 'enabled');
      const on = !!v;
      if (st.enabled === on) return;
      st.enabled = on;
      if (on) resumeStats(st);
      else flushStats(st);
    }
    get muted() { return trackOf(this, 'muted').muted; }
    get isolated() { trackOf(this, 'isolated'); return false; }
    get readyState() { return trackOf(this, 'readyState').readyState; }
    get contentHint() { return trackOf(this, 'contentHint').contentHint; }
    set contentHint(v) {
      const st = trackOf(this, 'contentHint');
      const s = String(v);
      if (CONTENT_HINTS[st.kind].includes(s)) st.contentHint = s;
    }
    get stats() {
      const st = trackOf(this, 'stats');
      // Media Capture Extensions: only a track of a capture device (or display) has stats; a canvas, an
      // element or a generator is not one.
      if (!st.source.device && !st.source.display) return null;
      if (!st.statsObject) {
        const obj = new (st.kind === 'video' ? MediaStreamTrackVideoStats : MediaStreamTrackAudioStats)(token);
        statsObjects.set(obj, { st, snap: null, latencies: { sum: 0, count: 0, min: 0, max: 0 } });
        st.statsObject = obj;
      }
      return st.statsObject;
    }
    stop() {
      endTrack(trackOf(this, 'stop'), true);
    }
    clone() {
      const st = trackOf(this, 'clone');
      const c = createTrack(st.cls, st.kind, st.source, {
        label: st.label, enabled: st.enabled, muted: st.muted, settings: O.assign({}, st.settings), constraints: copyConstraints(st.constraints),
        contentHint: st.contentHint, extra: st.extra, ended: st.readyState === 'ended',
      });
      // A clone of a cropped or restricted track keeps the target (and can change it on its own).
      const cs = tracks.get(c);
      cs.crop = st.crop;
      cs.restrict = st.restrict;
      if (generators.has(this)) generators.set(c, generators.get(this));
      return c;
    }
    getCapabilities() {
      const st = trackOf(this, 'getCapabilities');
      return st.source.capabilities();
    }
    getConstraints() {
      return copyConstraints(trackOf(this, 'getConstraints').constraints);
    }
    getSettings() {
      const st = trackOf(this, 'getSettings');
      if (st.source && st.source.extra && (st.source.extra.canvas || st.source.extra.dynamicSettings) && st.source.settings) {
        return O.assign({}, st.settings, st.source.settings());
      }
      return O.assign({}, st.settings);
    }
    applyConstraints(constraints = {}) {
      let st;
      try {
        st = trackOf(this, 'applyConstraints');
        const norm = parseConstraints(constraints, st.kind, st.source.props);
        const settings = reconfigure(st, norm);
        return new PromiseC((res) => {
          queueMicrotaskC(() => {
            if (settings) st.settings = settings;
            st.constraints = copyConstraints(constraints === undefined || constraints === null ? {} : constraints);
            res();
          });
        });
      } catch (e) {
        return reject(e);
      }
    }
  }
  idl(MediaStreamTrack, 'MediaStreamTrack');
  handler(MediaStreamTrack, 'mute', trackCheck);
  handler(MediaStreamTrack, 'unmute', trackCheck);
  handler(MediaStreamTrack, 'ended', trackCheck);
  handler(MediaStreamTrack, 'isolationchange', trackCheck);

  // New settings for `st` under `norm` (null: keep the current ones); throws OverconstrainedError.
  const reconfigure = (st, norm) => {
    const source = st.source;
    if (typeof source.select === 'function') return source.select(norm, st);
    // A source without selectable settings: only constraints on what it has can hold.
    const caps = source.capabilities();
    const check = (set, advanced) => {
      for (const name of O.keys(set)) {
        const c = set[name];
        if (!hasHard(c)) continue;
        if (!(name in caps)) {
          if (advanced) return false;
          if (SUPPORTED.includes(name)) throw overconstrained(name);
        }
      }
      return true;
    };
    check(norm.set, false);
    return null;
  };

  const createTrack = (Cls, kind, source, init) => registerTrack(new Cls(token, init.extra), Cls, kind, source, init);
  // The state of track object `t` (made by createTrack, or by a constructor the page calls).
  const registerTrack = (t, Cls, kind, source, init) => {
    const st = {
      object: t, cls: Cls, kind, id: init.id !== undefined ? init.id : uuid(), label: init.label !== undefined ? init.label : source.label || '',
      enabled: init.enabled !== undefined ? init.enabled : true, muted: !!init.muted,
      readyState: 'live', source, constraints: init.constraints || {}, settings: init.settings || source.settings(),
      contentHint: init.contentHint || '', statsObject: null, activeMs: 0, since: null, extra: init.extra,
      detached: false, subId: 0,
    };
    tracks.set(t, st);
    if (init.ended) {
      st.readyState = 'ended';
    } else {
      if (native.noteTrack) native.noteTrack(1);
      source.tracks.add(st);
      if (source.sharedId) subscribeTrack(st);
      resumeStats(st);
    }
    return t;
  };
  const makeTrack = (kind, source, init) => {
    if (!source.tracks) source.tracks = new Set();
    return createTrack(MediaStreamTrack, kind, source, init || {});
  };
  const trackSource = (track) => trackOf(track, 'trackSource').source;

  class CanvasCaptureMediaStreamTrack extends MediaStreamTrack {
    constructor(...args) {
      if (args[0] !== token) throw illegal('CanvasCaptureMediaStreamTrack');
      super(token);
      canvasOf.set(this, args[1]);
    }
    get canvas() {
      if (!canvasOf.has(this)) throw invocation('canvas', 'CanvasCaptureMediaStreamTrack');
      return canvasOf.get(this).canvas;
    }
    requestFrame() {
      if (!canvasOf.has(this)) throw invocation('requestFrame', 'CanvasCaptureMediaStreamTrack');
      const st = tracks.get(this);
      if (st.readyState === 'live') canvasOf.get(this).requested++;
    }
  }
  const canvasOf = new WeakMap();
  idl(CanvasCaptureMediaStreamTrack, 'CanvasCaptureMediaStreamTrack');

  // ---- MediaStream ----------------------------------------------------------------------------
  const streamCheck = (s) => {
    if (!streams.has(s)) throw new TypeErrorC('Illegal invocation');
  };
  const streamOf = (s, what) => {
    const st = streams.get(s);
    if (!st) throw invocation(what, 'MediaStream');
    return st;
  };
  const addUnique = (st, track) => {
    if (!st.tracks.includes(track)) st.tracks.push(track);
  };
  const uaAddTrack = (stream, track) => {
    const st = streams.get(stream);
    if (st.tracks.includes(track)) return;
    st.tracks.push(track);
    fire(stream, new MediaStreamTrackEvent('addtrack', { track }));
    checkElementStreams();
  };
  const uaRemoveTrack = (stream, track) => {
    const st = streams.get(stream);
    const i = st.tracks.indexOf(track);
    if (i < 0) return;
    st.tracks.splice(i, 1);
    fire(stream, new MediaStreamTrackEvent('removetrack', { track }));
    checkElementStreams();
  };
  class MediaStream extends EventTargetC {
    constructor(arg = undefined) {
      super();
      const st = { id: uuid(), tracks: [] };
      streams.set(this, st);
      if (arg !== undefined) {
        if (isStream(arg)) {
          for (const t of streams.get(arg).tracks) addUnique(st, t);
        } else {
          if (!isObj(arg) || typeof arg[Symbol.iterator] !== 'function') {
            throw new TypeErrorC("Failed to construct 'MediaStream': The provided value cannot be converted to a sequence.");
          }
          for (const t of arg) {
            if (!isTrack(t)) throw new TypeErrorC("Failed to construct 'MediaStream': Failed to convert value to 'MediaStreamTrack'.");
            addUnique(st, t);
          }
        }
      }
    }
    get id() { return streamOf(this, 'id').id; }
    get active() { return streamOf(this, 'active').tracks.some((t) => tracks.get(t).readyState === 'live'); }
    getAudioTracks() { return streamOf(this, 'getAudioTracks').tracks.filter((t) => tracks.get(t).kind === 'audio'); }
    getVideoTracks() { return streamOf(this, 'getVideoTracks').tracks.filter((t) => tracks.get(t).kind === 'video'); }
    getTracks() { return streamOf(this, 'getTracks').tracks.slice(); }
    getTrackById(id) {
      const st = streamOf(this, 'getTrackById');
      if (arguments.length < 1) throw new TypeErrorC("Failed to execute 'getTrackById' on 'MediaStream': 1 argument required, but only 0 present.");
      const s = String(id);
      return st.tracks.find((t) => tracks.get(t).id === s) || null;
    }
    addTrack(track) {
      const st = streamOf(this, 'addTrack');
      if (!isTrack(track)) throw new TypeErrorC("Failed to execute 'addTrack' on 'MediaStream': parameter 1 is not of type 'MediaStreamTrack'.");
      addUnique(st, track);
      checkElementStreams();
    }
    removeTrack(track) {
      const st = streamOf(this, 'removeTrack');
      if (!isTrack(track)) throw new TypeErrorC("Failed to execute 'removeTrack' on 'MediaStream': parameter 1 is not of type 'MediaStreamTrack'.");
      const i = st.tracks.indexOf(track);
      if (i >= 0) {
        st.tracks.splice(i, 1);
        checkElementStreams();
      }
    }
    clone() {
      const st = streamOf(this, 'clone');
      const c = new MediaStream();
      const cs = streams.get(c);
      for (const t of st.tracks) cs.tracks.push(t.clone());
      return c;
    }
  }
  idl(MediaStream, 'MediaStream');
  handler(MediaStream, 'addtrack', streamCheck);
  handler(MediaStream, 'removetrack', streamCheck);

  // ---- Sources: canvas, media element, fake devices -------------------------------------------
  const blackFrame = (w, h) => {
    const c = new OffscreenCanvas(MathC.max(1, w), MathC.max(1, h));
    const ctx = c.getContext('2d');
    ctx.fillStyle = '#000';
    ctx.fillRect(0, 0, c.width, c.height);
    return resolve(c.transferToImageBitmap());
  };
  const canvasSource = (canvas, frameRate) => {
    const extra = { canvas, requested: 0 };
    const source = {
      kind: 'video', label: '', tracks: new Set(), extra,
      capabilities: () => ({}),
      settings() {
        const s = { width: canvas.width, height: canvas.height, aspectRatio: canvas.height ? canvas.width / canvas.height : 0 };
        if (frameRate !== undefined) s.frameRate = frameRate;
        return s;
      },
      frameRate: frameRate === undefined ? NATIVE_FPS : frameRate,
      // The canvas as it is now (a snapshot: what drawing into it did so far). A canvas nothing was drawn on
      // has produced no frame (a getImageData() of it is no frame either, Chrome): nothing to show yet.
      pullFrame: () => {
        const w = canvas.width, h = canvas.height;
        const drawn = w && h ? native.canvasDrawn(canvas) : 0;
        if (!drawn) return null;
        if (drawn === 2) {
          const gl = canvas.getContext('webgl') || canvas.getContext('webgl2');
          if (gl && typeof gl.readPixels === 'function') {
            const px = new Uint8ClampedArray(w * h * 4);
            gl.readPixels(0, 0, w, h, gl.RGBA, gl.UNSIGNED_BYTE, px);
            return createImageBitmap(new ImageData(px, w, h));
          }
        }
        return createImageBitmap(canvas);
      },
    };
    return source;
  };

  const elementSource = (el, kind, tainted) => {
    // The response's own verdict (CORS, redirects), kept natively per load (`native.elementKinds`, bit 3): nothing
    // the page can patch (`currentSrc`, `location`) takes part.
    const crossOrigin = () => tainted;
    const source = {
      kind, label: '', tracks: new Set(), element: el, crossOrigin: crossOrigin(),
      capabilities: () => ({}),
      settings() {
        if (kind === 'video') {
          const w = el.videoWidth;
          const h = el.videoHeight;
          return { width: w, height: h, aspectRatio: h ? w / h : 0 };
        }
        return {};
      },
      frameRate: NATIVE_FPS,
    };
    if (kind === 'video') {
      source.pullFrame = () => {
        const w = el.videoWidth;
        const h = el.videoHeight;
        if (!w || !h || el.readyState < 2) return null;
        if (source.crossOrigin) return blackFrame(w, h);
        return createImageBitmap(el);
      };
    } else {
      // Same-origin playing media elements deliver silent PCM samples so MediaRecorder produces
      // non-empty audio chunks; cross-origin, paused, ended, or unready elements return null.
      source.pullAudio = (count) => {
        if (source.crossOrigin || el.paused || el.ended || el.readyState < 2) return null;
        return [new Float32Array(count)];
      };
      if (source.crossOrigin) source.noSamples = true;
    }
    return source;
  };

  const captureCanvas = (canvas, frameRate) => {
    if (frameRate !== undefined) {
      const f = +frameRate;
      if (f !== f || f < 0) throw new DOMExceptionC("Failed to execute 'captureStream' on 'HTMLCanvasElement': Given frame rate is not supported.", 'NotSupportedError');
    }
    const source = canvasSource(canvas, frameRate === undefined ? undefined : +frameRate);
    const track = createTrack(CanvasCaptureMediaStreamTrack, 'video', source, { extra: source.extra });
    const stream = new MediaStream();
    streams.get(stream).tracks.push(track);
    return stream;
  };

  const captureElement = (el) => {
    const stream = new MediaStream();
    const live = { audio: null, video: null };
    let dropping = 0;
    const drop = () => {
      for (const kind of ['audio', 'video']) {
        const t = live[kind];
        if (!t) continue;
        live[kind] = null;
        const st = tracks.get(t);
        // The track ends first, the stream drops it in a later task.
        endTrack(st, false);
        dropping++;
        task(() => {
          uaRemoveTrack(stream, t);
          task(() => { dropping--; });
        });
      }
    };
    const sync = () => {
      if (dropping > 0) {
        task(sync);
        return;
      }
      const kinds = native.elementKinds(el);
      if (!(kinds & 4) || el.ended) return;
      for (const [kind, bit] of [['video', 2], ['audio', 1]]) {
        if (!(kinds & bit) || live[kind]) continue;
        const source = elementSource(el, kind, !!(kinds & 8));
        const track = createTrack(MediaStreamTrack, kind, source, { muted: source.crossOrigin || !!source.noSamples });
        live[kind] = track;
        uaAddTrack(stream, track);
      }
    };
    for (const type of ['loadedmetadata', 'loadeddata', 'playing', 'play', 'seeked']) el.addEventListener(type, sync);
    el.addEventListener('ended', drop);
    el.addEventListener('emptied', drop);
    el.addEventListener('error', drop);
    // HTML: a media element that is playing is not garbage collected, whatever the page still references
    // (its events, and the tracks that follow them, must go on). The page may hold only the stream.
    const keep = { el, stream };
    const hold = () => playingCaptures.add(keep);
    const release = () => playingCaptures.delete(keep);
    el.addEventListener('play', hold);
    el.addEventListener('playing', hold);
    el.addEventListener('pause', () => {
      if (!el.ended) release();
    });
    // (After the removetrack events the ended event leads to: a page listening only for those is not left to the GC.)
    el.addEventListener('ended', () => task(() => task(() => task(() => { if (el.paused) release(); }))));
    el.addEventListener('emptied', release);
    el.addEventListener('error', release);
    if (!el.paused) hold();
    sync();
    return stream;
  };
  const playingCaptures = new Set();

  // Fake camera: a moving test pattern with a frame counter, drawn per request from the track's
  // own timeline (frame index = elapsed time x native rate).
  const fakeCameraSource = (d, cand, r) => {
    let started = null;
    let camCanvas = null, camCtx = null, camW = 0, camH = 0;
    const source = {
      kind: 'video', label: d.label, tracks: new Set(), device: d, native: cand,
      frameRate: NATIVE_FPS,
      capabilities: () => videoCapabilities(d),
      settings: () => videoSettingsOf(cand, r),
      select(norm, st) {
        const cands = videoCandidates([d]);
        const { cand: c2, r: r2 } = selectSettings('video', cands, norm);
        return videoSettingsOf(c2, r2);
      },
      pullFrame(settings) {
        const w = (settings && settings.width) || cand.format[0];
        const h = (settings && settings.height) || cand.format[1];
        if (started === null) started = perfNow();
        const index = MathC.floor(((perfNow() - started) / 1000) * NATIVE_FPS);
        if (!camCanvas || camW !== w || camH !== h) {
          camCanvas = new OffscreenCanvas(w, h);
          camCtx = camCanvas.getContext('2d');
          camW = w;
          camH = h;
        }
        const ctx = camCtx;
        const bars = ['#c0c0c0', '#c0c000', '#00c0c0', '#00c000', '#c000c0', '#c00000', '#0000c0'];
        const bw = w / bars.length;
        for (let i = 0; i < bars.length; i++) {
          ctx.fillStyle = bars[i];
          ctx.fillRect(i * bw, 0, bw + 1, h * 0.75);
        }
        ctx.fillStyle = '#101010';
        ctx.fillRect(0, h * 0.75, w, h * 0.25);
        const size = MathC.max(2, MathC.min(w, h) / 8);
        const t = (index % 100) / 100;
        const x = (w - size) * (t < 0.5 ? t * 2 : 2 - t * 2);
        ctx.fillStyle = '#ffffff';
        ctx.fillRect(x, h * 0.75 - size, size, size);
        ctx.fillStyle = '#ffffff';
        ctx.font = `${MathC.max(6, MathC.round(h / 10))}px sans-serif`;
        ctx.fillText(String(index), 4, h - 4);
        return resolve(camCanvas.transferToImageBitmap());
      },
      stop() {
        started = null;
        camCanvas = null;
        camCtx = null;
        camW = 0;
        camH = 0;
      },
    };
    return source;
  };

  // Fake microphone: a 440 Hz beep for the first 100 ms of every second, silence in between.
  const fakeMicSource = (d, cand, r) => {
    let position = 0;
    const source = {
      kind: 'audio', label: d.label, tracks: new Set(), device: d, native: cand, latencyMs: 10,
      capabilities: () => audioCapabilities(d),
      settings: () => audioSettingsOf(cand, r),
      select(norm) {
        const { cand: c2, r: r2 } = selectSettings('audio', [{ device: d }], norm);
        return audioSettingsOf(c2, r2);
      },
      pullAudio(count) {
        const channels = r.settings.channelCount;
        const data = new Float32Array(count);
        for (let i = 0; i < count; i++) {
          const n = position + i;
          const within = n % AUDIO_RATE;
          data[i] = within < AUDIO_RATE / 10 ? 0.5 * MathC.sin((2 * MathC.PI * 440 * n) / AUDIO_RATE) : 0;
        }
        position += count;
        const out = [];
        for (let c = 0; c < channels; c++) out.push(c === 0 ? data : data.slice());
        return out;
      },
    };
    return source;
  };

  // ---- Device enumeration and getUserMedia() --------------------------------------------------
  const exposed = { audioinput: false, videoinput: false, audiooutput: false };
  const exposedOutputs = new Set();
  class MediaDeviceInfo {
    constructor(t, info) {
      if (t !== token) throw illegal('MediaDeviceInfo');
      infoOf.set(this, info);
    }
    get deviceId() { return infoFor(this, 'deviceId').deviceId; }
    get kind() { return infoFor(this, 'kind').kind; }
    get label() { return infoFor(this, 'label').label; }
    get groupId() { return infoFor(this, 'groupId').groupId; }
    toJSON() {
      const i = infoFor(this, 'toJSON');
      return { deviceId: i.deviceId, kind: i.kind, label: i.label, groupId: i.groupId };
    }
  }
  const infoOf = new WeakMap();
  const infoFor = (o, what) => {
    const i = infoOf.get(o);
    if (!i) throw invocation(what, 'MediaDeviceInfo');
    return i;
  };
  idl(MediaDeviceInfo, 'MediaDeviceInfo');
  O.defineProperty(MediaDeviceInfo, 'length', { value: 0, configurable: true });
  const deviceChangeData = new WeakMap();
  class DeviceChangeEvent extends EventC {
    constructor(type, init = {}) {
      if (arguments.length < 1) throw new TypeErrorC("Failed to construct 'DeviceChangeEvent': 1 argument required, but only 0 present.");
      if (init !== undefined && init !== null && !isObj(init)) {
        throw new TypeErrorC("Failed to construct 'DeviceChangeEvent': The provided value is not of type 'DeviceChangeEventInit'.");
      }
      const d = init || {};
      const list = [];
      if (d.devices !== undefined) {
        if (!isObj(d.devices) || typeof d.devices[SymbolIterator] !== 'function') {
          throw new TypeErrorC("Failed to construct 'DeviceChangeEvent': Failed to read the 'devices' property from 'DeviceChangeEventInit': The provided value cannot be converted to a sequence.");
        }
        const it = apply(d.devices[SymbolIterator], d.devices, []);
        for (let step = it.next(); !step.done; step = it.next()) {
          if (!infoOf.has(step.value)) {
            throw new TypeErrorC("Failed to construct 'DeviceChangeEvent': Failed to read the 'devices' property from 'DeviceChangeEventInit': Failed to convert value to 'MediaDeviceInfo'.");
          }
          list.push(step.value);
        }
      }
      super(String(type), d);
      deviceChangeData.set(this, {
        devices: O.freeze(list),
        userInsertedDevices: O.freeze([]),
      });
    }
    get devices() {
      const st = deviceChangeData.get(this);
      if (!st) throw invocation('devices', 'DeviceChangeEvent');
      return st.devices;
    }
    get userInsertedDevices() {
      const st = deviceChangeData.get(this);
      if (!st) throw invocation('userInsertedDevices', 'DeviceChangeEvent');
      return st.userInsertedDevices;
    }
  }
  idl(DeviceChangeEvent, 'DeviceChangeEvent');
  class InputDeviceInfo extends MediaDeviceInfo {
    getCapabilities() {
      const i = infoFor(this, 'getCapabilities');
      if (!i.device || !i.deviceId) return {};
      return i.kind === 'videoinput' ? videoCapabilities(i.device) : audioCapabilities(i.device);
    }
  }
  idl(InputDeviceInfo, 'InputDeviceInfo');

  const enumerate = () => {
    if (!native.fakeDevices()) return [];
    const list = devices_();
    const allowOutput = native.policy('speaker-selection');
    const allowCamera = native.policy('camera');
    const allowMic = native.policy('microphone');
    const out = [];
    const seenKind = {};
    for (const d of list) {
      if (d.kind === 'audiooutput' && !allowOutput) continue;
      if (d.kind === 'videoinput' && !allowCamera) continue;
      if (d.kind === 'audioinput' && !allowMic) continue;
      const id = deviceId(d);
      const isExposed = d.kind === 'audiooutput'
        ? (exposed.audiooutput || exposedOutputs.has(id))
        : exposed[d.kind];
      if (isExposed) {
        out.push(new (d.kind === 'audiooutput' ? MediaDeviceInfo : InputDeviceInfo)(token, { deviceId: id, kind: d.kind, label: d.label, groupId: groupId(d), device: d }));
      } else if (d.kind !== 'audiooutput' && !seenKind[d.kind]) {
        // Before a successful getUserMedia() for an input kind: one entry without identifying data.
        seenKind[d.kind] = true;
        out.push(new InputDeviceInfo(token, { deviceId: '', kind: d.kind, label: '', groupId: '', device: d }));
      }
    }
    return out;
  };
  const selectAudioOutput = (options = {}) => {
    if (options !== undefined && options !== null && typeof options !== 'object') {
      throw new TypeErrorC("Failed to execute 'selectAudioOutput' on 'MediaDevices': The provided value is not of type 'AudioOutputOptions'.");
    }
    if (!native.policy('speaker-selection')) {
      throw new DOMExceptionC("Access to the feature 'speaker-selection' is disallowed by permissions policy.", 'NotAllowedError');
    }
    if (!native.consumeActivation()) {
      throw new DOMExceptionC("Failed to execute 'selectAudioOutput' on 'MediaDevices': User activation is required.", 'InvalidStateError');
    }
    if (!native.fakeDevices()) {
      throw new DOMExceptionC('No audio output device available.', 'NotFoundError');
    }
    const outputs = devices_().filter((d) => d.kind === 'audiooutput');
    if (!outputs.length) {
      throw new DOMExceptionC('No audio output device available.', 'NotFoundError');
    }
    const reqId = options != null && options.deviceId !== undefined ? String(options.deviceId) : '';
    const picked = reqId !== '' ? outputs.find((d) => deviceId(d) === reqId) : outputs[0];
    if (!picked) {
      throw new DOMExceptionC('The requested audio output device was not found.', 'NotFoundError');
    }
    const id = deviceId(picked);
    exposedOutputs.add(id);
    return new MediaDeviceInfo(token, { deviceId: id, kind: picked.kind, label: picked.label, groupId: groupId(picked), device: picked });
  };
  // The ids `enumerateDevices()` currently gives the audio outputs (none until a device kind was exposed),
  // for Web Audio's `sinkId` validation.
  const outputDeviceIds = () => enumerate().filter((d) => d.kind === 'audiooutput').map((d) => d.deviceId).filter((id) => id !== '');
  // HTMLMediaElement.sinkId / setSinkId() (Audio Output Devices): the choice is only recorded, an element
  // has no real output device here. An unknown id rejects NotFoundError; the new value is set in a task.
  const mediaSinks = new WeakMap();
  const mediaSinkId = (el) => mediaSinks.get(el) || '';
  const mediaSetSinkId = (el, sinkId) => {
    const id = `${sinkId}`;
    if (!native.policy('speaker-selection')) {
      return PromiseC.reject(new DOMExceptionC("Access to the feature 'speaker-selection' is disallowed by permissions policy.", 'NotAllowedError'));
    }
    if (id !== '' && !outputDeviceIds().includes(id)) {
      return PromiseC.reject(new DOMExceptionC('The device was not found.', 'NotFoundError'));
    }
    if (id === mediaSinkId(el)) {
      return PromiseC.resolve(undefined);
    }
    return new PromiseC((resolve) => setTimeoutC(() => { mediaSinks.set(el, id); resolve(); }, 0));
  };
  const supportedConstraints = () => {
    const o = {};
    for (const name of SUPPORTED) o[name] = true;
    return o;
  };
  const PTZ = ['pan', 'tilt', 'zoom'];
  const kindDict = (v, kind, member) => {
    if (v === undefined || v === null || v === false) return null;
    if (v === true) return { set: {}, advanced: [], raw: {} };
    if (!isObj(v)) {
      // Web IDL: (boolean or MediaTrackConstraints): any other primitive is a boolean.
      return v ? { set: {}, advanced: [], raw: {} } : null;
    }
    const norm = parseConstraints(v, kind);
    norm.raw = v;
    for (const name of PTZ) {
      const c = norm.set[name];
      if (kind === 'video' && c && hasHard(c)) throw new TypeErrorC('Pan, tilt, zoom permission is required for exact, min and max constraints.');
      for (const a of norm.advanced) {
        if (kind === 'video' && a[name] && hasHard(a[name])) throw new TypeErrorC('Pan, tilt, zoom permission is required for advanced constraints.');
      }
    }
    return norm;
  };
  const getUserMedia = (constraints) => {
    if (constraints === undefined) constraints = {};
    if (!isObj(constraints)) throw new TypeErrorC("Failed to execute 'getUserMedia' on 'MediaDevices': The provided value is not of type 'MediaStreamConstraints'.");
    const audio = kindDict(constraints.audio, 'audio');
    const video = kindDict(constraints.video, 'video');
    if (!audio && !video) throw new TypeErrorC("Failed to execute 'getUserMedia' on 'MediaDevices': At least one of audio and video must be requested");
    // Permissions Policy (`microphone` for audio, `camera` for video) and user permission state.
    const microphone = audio ? native.policy('microphone') && native.permission('microphone') !== 'denied' : true;
    const camera = video ? native.policy('camera') && native.permission('camera') !== 'denied' : true;
    if (!microphone || !camera) throw new DOMExceptionC('Permission denied', 'NotAllowedError');
    if (!native.fakeDevices()) throw new DOMExceptionC('Requested device not found', 'NotFoundError');
    const list = devices_();
    const picked = [];
    if (video) {
      const devs = list.filter((d) => d.kind === 'videoinput');
      const { cand, r } = selectSettings('video', videoCandidates(devs), video);
      picked.push(['video', cand, r, video]);
    }
    if (audio) {
      const devs = list.filter((d) => d.kind === 'audioinput').map((device) => ({ device }));
      const { cand, r } = selectSettings('audio', devs, audio);
      picked.push(['audio', cand, r, audio]);
    }
    const stream = new MediaStream();
    for (const [kind, cand, r, norm] of picked) {
      const d = cand.device;
      const source = kind === 'video' ? fakeCameraSource(d, cand, r) : fakeMicSource(d, cand, r);
      const track = createTrack(MediaStreamTrack, kind, source, { constraints: copyConstraints(norm.raw) });
      streams.get(stream).tracks.push(track);
      if (kind === 'video') exposed.videoinput = true;
      else exposed.audioinput = exposed.audiooutput = true;
    }
    return stream;
  };

  // ---- Display capture: getDisplayMedia(), CaptureController, CropTarget, RestrictionTarget ----------
  // A headless browser has one thing a user could share: the page's own viewport. Its frames are real:
  // `native.displayFrame(element)` paints the document (or `element` alone) with the renderer, so a
  // screenshot, a <video> showing the stream and a canvas drawing it all show the page. Frames are made
  // when something asks (a <video> pulling, grabFrame()), at most `frameRate` per second: no timer runs
  // for an idle capture. Not captured: system audio, the cursor, another window or monitor (every
  // surface type is the viewport; `displaySurface` reports the type that was asked for), and
  // position:fixed content while the page is scrolled.
  const DISPLAY_FPS = 30;
  const SURFACES = ['monitor', 'window', 'browser'];
  const FOCUS_BEHAVIORS = ['focus-capturing-application', 'focus-captured-surface', 'no-focus-change'];
  const ElementC = typeof Element === 'function' ? Element : null;
  // The viewport's size, read natively and clamped there (a page's own `innerWidth` getter takes no part).
  const displayNative = () => native.displayViewport();
  const displayId = (surface) => hex64('display:' + surface);
  const pageBackground = () => {
    try {
      for (const el of [document.documentElement, document.body]) {
        const c = el && getComputedStyle(el).backgroundColor;
        if (c && c !== 'transparent' && c !== 'rgba(0, 0, 0, 0)') return c;
      }
    } catch (e) {
      /* no document */
    }
    return '#fff';
  };

  // CaptureController (Screen Capture): the page's handle on a capture it started. Without a window
  // system there is nothing to focus, so setFocusBehavior() only validates and records.
  const controllers = new WeakMap();
  const controllerOf = (c, what) => {
    const st = controllers.get(c);
    if (!st) throw invocation(what, 'CaptureController');
    return st;
  };
  class CaptureController extends EventTargetC {
    constructor() {
      super();
      // state: unbound -> pending (getDisplayMedia() is running) -> active (the stream was made) | failed.
      controllers.set(this, { state: 'unbound', track: null, surface: null, opportunity: false, focus: null, focusSet: false });
    }
    setFocusBehavior(focusBehavior) {
      const c = controllerOf(this, 'setFocusBehavior');
      if (arguments.length < 1) throw new TypeErrorC("Failed to execute 'setFocusBehavior' on 'CaptureController': 1 argument required, but only 0 present.");
      const value = String(focusBehavior);
      if (!FOCUS_BEHAVIORS.includes(value)) {
        throw new TypeErrorC(`Failed to execute 'setFocusBehavior' on 'CaptureController': The provided value '${value}' is not a valid enum value of type CaptureStartFocusBehavior.`);
      }
      const bad = (message) => new DOMExceptionC(`Failed to execute 'setFocusBehavior' on 'CaptureController': ${message}`, 'InvalidStateError');
      if (c.state === 'failed') throw bad('The capture did not start.');
      if (c.state === 'active') {
        if (tracks.get(c.track).readyState !== 'live') throw bad('The capture has stopped.');
        // Only a window or a tab can be focused, and only in the task that got the stream, once.
        if (c.surface === 'monitor') throw bad('Focus behavior cannot be set when capturing a monitor.');
        if (!c.opportunity) throw bad('The window of opportunity to set the focus behavior has closed.');
      }
      if (c.state !== 'unbound' && c.focusSet) throw bad('The focus behavior was already set.');
      c.focus = value;
      if (c.state !== 'unbound') c.focusSet = true;
    }
  }
  handler(CaptureController, 'capturedmousechange', (c) => controllerOf(c, 'oncapturedmousechange'));
  idl(CaptureController, 'CaptureController');

  const capturedMouseEvents = new WeakMap();
  const parseSurfaceCoord = (v, name) => {
    if (v === undefined) return -1;
    const n = Number(v);
    if (!Number.isFinite(n)) {
      throw new RangeError(`Failed to construct 'CapturedMouseEvent': The '${name}' value is outside [-1, 2147483647].`);
    }
    const trunc = MathC.trunc(n);
    if (trunc < -1 || trunc > 2147483647) {
      throw new RangeError(`Failed to construct 'CapturedMouseEvent': The '${name}' value (${trunc}) is outside [-1, 2147483647].`);
    }
    return trunc === 0 ? 0 : trunc;
  };
  class CapturedMouseEvent extends EventC {
    constructor(type, init = undefined) {
      if (arguments.length < 1) {
        throw new TypeErrorC("Failed to construct 'CapturedMouseEvent': 1 argument required, but only 0 present.");
      }
      if (init !== undefined && init !== null && typeof init !== 'object') {
        throw new TypeErrorC("Failed to construct 'CapturedMouseEvent': The provided value is not of type 'CapturedMouseEventInit'.");
      }
      const surfaceX = parseSurfaceCoord(init != null ? init.surfaceX : undefined, 'surfaceX');
      const surfaceY = parseSurfaceCoord(init != null ? init.surfaceY : undefined, 'surfaceY');
      if ((surfaceX === -1) !== (surfaceY === -1)) {
        throw new RangeError("Failed to construct 'CapturedMouseEvent': Both 'surfaceX' and 'surfaceY' must be -1 or both must be non-negative.");
      }
      super(type, init == null ? undefined : init);
      capturedMouseEvents.set(this, { surfaceX, surfaceY });
    }
    get surfaceX() {
      const st = capturedMouseEvents.get(this);
      if (!st) throw invocation('surfaceX', 'CapturedMouseEvent');
      return st.surfaceX;
    }
    get surfaceY() {
      const st = capturedMouseEvents.get(this);
      if (!st) throw invocation('surfaceY', 'CapturedMouseEvent');
      return st.surfaceY;
    }
  }
  idl(CapturedMouseEvent, 'CapturedMouseEvent');

  // CropTarget (Region Capture) and RestrictionTarget (Element Capture): opaque tokens naming an element.
  const regionTargets = new WeakMap(); // token -> element
  const elementTargets = new WeakMap(); // element -> { crop, restrict }
  const isElement = (v) => ElementC !== null && isObj(v) && v instanceof ElementC;
  const targetFor = (cls, kind, el) => {
    let rec = elementTargets.get(el);
    if (!rec) elementTargets.set(el, (rec = {}));
    if (!rec[kind]) {
      rec[kind] = new cls(token);
      regionTargets.set(rec[kind], el);
    }
    return rec[kind];
  };
  class CropTarget {
    constructor(t) {
      if (t !== token) throw illegal('CropTarget');
    }
    static fromElement(element) {
      try {
        if (arguments.length < 1) throw new TypeErrorC("Failed to execute 'fromElement' on 'CropTarget': 1 argument required, but only 0 present.");
        if (!isElement(element)) throw new TypeErrorC("Failed to execute 'fromElement' on 'CropTarget': parameter 1 is not of type 'Element'.");
        return resolve(targetFor(CropTarget, 'crop', element));
      } catch (e) {
        return reject(e);
      }
    }
  }
  idl(CropTarget, 'CropTarget');
  class RestrictionTarget {
    constructor(t) {
      if (t !== token) throw illegal('RestrictionTarget');
    }
    static fromElement(element) {
      try {
        if (arguments.length < 1) throw new TypeErrorC("Failed to execute 'fromElement' on 'RestrictionTarget': 1 argument required, but only 0 present.");
        if (!isElement(element)) throw new TypeErrorC("Failed to execute 'fromElement' on 'RestrictionTarget': parameter 1 is not of type 'Element'.");
        return resolve(targetFor(RestrictionTarget, 'restrict', element));
      } catch (e) {
        return reject(e);
      }
    }
  }
  idl(RestrictionTarget, 'RestrictionTarget');
  // Web IDL static operations are enumerable.
  for (const cls of [CropTarget, RestrictionTarget]) {
    O.defineProperty(cls, 'fromElement', { enumerable: true });
  }

  // Element Capture "elements eligible for restriction": the element is a stacking context and has one
  // box fragment (an element split over columns, pages or lines cannot be painted alone).
  const makesStackingContext = (el) => {
    let cs;
    try {
      cs = globalThis.getComputedStyle(el);
    } catch (e) {
      return false;
    }
    if (cs.opacity !== '' && cs.opacity !== '1') return true;
    for (const p of ['transform', 'filter', 'backdrop-filter', 'perspective', 'clip-path', 'mask-image', 'scale', 'rotate', 'translate']) {
      const v = cs.getPropertyValue(p);
      if (v && v !== 'none') return true;
    }
    if (cs.isolation === 'isolate') return true;
    if (cs.mixBlendMode && cs.mixBlendMode !== 'normal') return true;
    if (cs.position === 'fixed' || cs.position === 'sticky') return true;
    if (cs.zIndex !== 'auto' && cs.zIndex !== '' && (cs.position !== 'static' || /flex|grid/.test(getComputedStyle(el.parentElement || el).display))) return true;
    if (/paint|layout|strict|content/.test(cs.contain || '')) return true;
    return /size/.test(cs.containerType || '');
  };
  const eligibleForRestriction = (el) => {
    if (!el.isConnected || !makesStackingContext(el)) return false;
    return el.getClientRects().length <= 1;
  };

  // The source of a display capture track.
  const displaySource = (surface) => {
    const caps = () => {
      const [w, h] = displayNative();
      return {
        width: { min: 1, max: w },
        height: { min: 1, max: h },
        aspectRatio: { min: 1 / h, max: w },
        frameRate: { min: 1, max: DISPLAY_FPS },
        resizeMode: ['none', 'crop-and-scale'],
        deviceId: displayId(surface),
        displaySurface: surface,
        logicalSurface: surface !== 'monitor',
        cursor: ['never'],
      };
    };
    // The size and rate under a parsed constraint set: a capture is only ever scaled down, keeping the
    // aspect ratio (Chrome), so one asked dimension decides the other.
    const settingsFor = (norm) => {
      const [nw, nh] = displayNative();
      const cw = norm.set.width;
      const ch = norm.set.height;
      let k = 1;
      if (cw) {
        const w = pickNum(cw, 1, nw, true, undefined);
        if (w === null) throw overconstrained('width');
        k = MathC.min(k, w / nw);
      }
      if (ch) {
        const h = pickNum(ch, 1, nh, true, undefined);
        if (h === null) throw overconstrained('height');
        k = MathC.min(k, h / nh);
      }
      let w = MathC.max(1, MathC.round(nw * k));
      let h = MathC.max(1, MathC.round(nh * k));
      if (cw && !ch) w = pickNum(cw, 1, nw, true, undefined);
      if (ch && !cw) h = pickNum(ch, 1, nh, true, undefined);
      let frameRate = DISPLAY_FPS;
      if (norm.set.frameRate) {
        frameRate = pickNum(norm.set.frameRate, 1, DISPLAY_FPS, false, DISPLAY_FPS);
        if (frameRate === null) throw overconstrained('frameRate');
      }
      const ar = norm.set.aspectRatio;
      if (ar && pickNum(ar, 1 / nh, nw, false, undefined) === null) throw overconstrained('aspectRatio');
      for (const name of ['displaySurface', 'logicalSurface', 'cursor']) {
        const c = norm.set[name];
        if (c && c.exact !== undefined && !(name === 'logicalSurface' ? c.exact === (surface !== 'monitor') : c.exact.includes(name === 'cursor' ? 'never' : surface))) {
          throw overconstrained(name);
        }
      }
      return {
        width: w, height: h, aspectRatio: w / h, frameRate, deviceId: displayId(surface), resizeMode: 'none',
        displaySurface: surface, logicalSurface: surface !== 'monitor', cursor: 'never',
        screenPixelRatio: globalThis.devicePixelRatio || 1,
      };
    };
    const source = {
      kind: 'video', label: 'web-contents-media-stream://' + surface, tracks: new Set(), display: true, props: DISPLAY_PROPS,
      frameRate: DISPLAY_FPS,
      capabilities: caps,
      select: (norm) => settingsFor(norm),
      initial: (norm) => settingsFor(norm),
      settings: () => settingsFor({ set: {}, advanced: [] }),
      // The viewport as it is now (cropTo(): the cropped element's box in it; restrictTo(): the element
      // alone), scaled to the track's size. Null when there is nothing to show (an element that is gone,
      // empty or not eligible).
      pullFrame(settings, st) {
        const restrict = st && st.restrict;
        const crop = st && st.crop;
        if (restrict && !eligibleForRestriction(restrict)) return null;
        const [vw, vh] = displayNative();
        // (The native side cuts the viewport out of the painted page, and refuses an element too big to paint.)
        const img = native.displayFrame(restrict || null);
        if (!img) return null;
        const [iw, ih, bytes] = img;
        let sx = 0;
        let sy = 0;
        let sw = iw;
        let sh = ih;
        if (!restrict) {
          // (the image is the viewport's part of the page, from its top left)
          sw = vw;
          sh = vh;
          if (crop) {
            if (!crop.isConnected) return null;
            const r = crop.getBoundingClientRect();
            const x0 = MathC.max(0, r.left);
            const y0 = MathC.max(0, r.top);
            const x1 = MathC.min(vw, r.right);
            const y1 = MathC.min(vh, r.bottom);
            if (!(x1 > x0 && y1 > y0)) return null;
            sx += x0;
            sy += y0;
            sw = x1 - x0;
            sh = y1 - y0;
          }
        }
        const k = settings && settings.width ? MathC.min(1, settings.width / vw) : 1;
        const ow = MathC.max(1, MathC.round(sw * k));
        const oh = MathC.max(1, MathC.round(sh * k));
        const full = new OffscreenCanvas(iw, ih);
        full.getContext('2d').putImageData(new ImageData(new Uint8ClampedArray(bytes.buffer, bytes.byteOffset, bytes.byteLength), iw, ih), 0, 0);
        const out = new OffscreenCanvas(ow, oh);
        const ctx = out.getContext('2d');
        if (!restrict) {
          // Where the document paints nothing (a page shorter than the viewport) the canvas background shows:
          // the root's or the body's. The image is the viewport's part of the page; a cropped capture shows
          // the element's box of it.
          ctx.fillStyle = pageBackground();
          ctx.fillRect(0, 0, ow, oh);
          ctx.drawImage(full, 0, 0, iw, ih, -sx * k, -sy * k, iw * k, ih * k);
        } else {
          ctx.drawImage(full, 0, 0, iw, ih, 0, 0, ow, oh);
        }
        return resolve(out.transferToImageBitmap());
      },
    };
    return source;
  };

  const displayAudioSource = (surface, rawAudio) => {
    const hasProp = (k) => isObj(rawAudio) && k in rawAudio;
    const restrictOwnAudio = hasProp('restrictOwnAudio') ? !!rawAudio.restrictOwnAudio : false;
    const suppressLocalAudioPlayback = hasProp('suppressLocalAudioPlayback') ? !!rawAudio.suppressLocalAudioPlayback : false;
    const baseSettings = () => ({
      deviceId: displayId(surface) + ':audio',
      sampleRate: AUDIO_RATE,
      sampleSize: 16,
      channelCount: 2,
      echoCancellation: false,
      autoGainControl: false,
      noiseSuppression: false,
      restrictOwnAudio,
      suppressLocalAudioPlayback,
    });
    return {
      kind: 'audio',
      label: 'web-contents-media-stream://' + surface,
      tracks: new Set(),
      display: true,
      props: O.assign({}, AUDIO_PROPS, { restrictOwnAudio: BOOL, suppressLocalAudioPlayback: BOOL }),
      capabilities: () => ({
        deviceId: displayId(surface) + ':audio',
        sampleRate: { min: AUDIO_RATE, max: AUDIO_RATE },
        sampleSize: { min: 16, max: 16 },
        channelCount: { min: 1, max: 2 },
        echoCancellation: [true, false],
        autoGainControl: [true, false],
        noiseSuppression: [true, false],
      }),
      settings: baseSettings,
      select: () => baseSettings(),
      pullAudio(count) {
        const z = new Float32Array(count);
        return [z, z.slice()];
      },
      stop() {},
    };
  };

  class BrowserCaptureMediaStreamTrack extends MediaStreamTrack {
    constructor(...args) {
      if (args[0] !== token) throw illegal('BrowserCaptureMediaStreamTrack');
      super(token);
    }
    cropTo(cropTarget) {
      try {
        const st = trackOf(this, 'cropTo');
        if (arguments.length < 1) throw new TypeErrorC("Failed to execute 'cropTo' on 'BrowserCaptureMediaStreamTrack': 1 argument required, but only 0 present.");
        if (cropTarget !== null && !(isObj(cropTarget) && cropTarget instanceof CropTarget && regionTargets.has(cropTarget))) {
          throw new TypeErrorC("Failed to execute 'cropTo' on 'BrowserCaptureMediaStreamTrack': parameter 1 is not of type 'CropTarget'.");
        }
        if (st.readyState === 'ended') throw new DOMExceptionC('The track is ended.', 'InvalidStateError');
        st.crop = cropTarget === null ? undefined : regionTargets.get(cropTarget);
        // Settled in a later task: a frame already being made when the call came is out by then.
        return new PromiseC((res) => task(() => res(undefined)));
      } catch (e) {
        return reject(e);
      }
    }
    restrictTo(restrictionTarget) {
      try {
        const st = trackOf(this, 'restrictTo');
        if (arguments.length < 1) throw new TypeErrorC("Failed to execute 'restrictTo' on 'BrowserCaptureMediaStreamTrack': 1 argument required, but only 0 present.");
        if (restrictionTarget !== null && !(isObj(restrictionTarget) && restrictionTarget instanceof RestrictionTarget && regionTargets.has(restrictionTarget))) {
          throw new TypeErrorC("Failed to execute 'restrictTo' on 'BrowserCaptureMediaStreamTrack': parameter 1 is not of type 'RestrictionTarget'.");
        }
        if (st.readyState === 'ended') throw new DOMExceptionC('The track is ended.', 'InvalidStateError');
        st.restrict = restrictionTarget === null ? undefined : regionTargets.get(restrictionTarget);
        return new PromiseC((res) => task(() => res(undefined)));
      } catch (e) {
        return reject(e);
      }
    }
    clone() {
      return super.clone();
    }
  }
  idl(BrowserCaptureMediaStreamTrack, 'BrowserCaptureMediaStreamTrack');

  const ENUMS = {
    audioSelection: ['AudioSelectionPreferenceEnum', ['preferred']],
    monitorTypeSurfaces: ['MonitorTypeSurfacesEnum', ['include', 'exclude']],
    selfBrowserSurface: ['SelfCapturePreferenceEnum', ['include', 'exclude']],
    surfaceSwitching: ['SurfaceSwitchingPreferenceEnum', ['include', 'exclude']],
    systemAudio: ['SystemAudioPreferenceEnum', ['include', 'exclude']],
    windowAudio: ['WindowAudioPreferenceEnum', ['system', 'window', 'exclude']],
  };
  // MediaDevices.getDisplayMedia(): Web IDL conversion of the dictionary, the Permissions Policy
  // (`display-capture`), transient activation (consumed), then the options the spec rejects.
  const getDisplayMedia = (options) => {
    if (options === undefined || options === null) options = {};
    if (!isObj(options)) throw new TypeErrorC("Failed to execute 'getDisplayMedia' on 'MediaDevices': The provided value is not of type 'DisplayMediaStreamOptions'.");
    const read = {};
    // Members are read in lexicographic order (Web IDL).
    const names = ['audio', 'audioSelection', 'controller', 'monitorTypeSurfaces', 'selfBrowserSurface', 'surfaceSwitching', 'systemAudio', 'video', 'windowAudio'];
    for (const name of names) {
      const v = options[name];
      if (v === undefined) continue;
      if (ENUMS[name]) {
        const s = String(v);
        if (!ENUMS[name][1].includes(s)) {
          throw new TypeErrorC(`Failed to execute 'getDisplayMedia' on 'MediaDevices': Failed to read the '${name}' property from 'DisplayMediaStreamOptions': The provided value '${s}' is not a valid enum value of type ${ENUMS[name][0]}.`);
        }
        read[name] = s;
      } else if (name === 'controller') {
        if (!isObj(v) || !controllers.has(v)) {
          throw new TypeErrorC("Failed to execute 'getDisplayMedia' on 'MediaDevices': Failed to read the 'controller' property from 'DisplayMediaStreamOptions': The provided value is not of type 'CaptureController'.");
        }
        read.controller = v;
      } else {
        read[name] = v;
      }
    }
    if (!native.policy('display-capture')) throw new DOMExceptionC('Access to the feature "display-capture" is disallowed by permissions policy.', 'NotAllowedError');
    if (!native.consumeActivation()) throw new DOMExceptionC('getDisplayMedia() requires transient activation (a user gesture).', 'InvalidStateError');
    // No one is there to pick a surface: as with the fake devices, the embedder opts in (Chrome's
    // --use-fake-device-for-media-stream / PYRO_FAKE_MEDIA_DEVICES, which also auto-accepts the picker);
    // otherwise the request is declined as a user who dismisses the picker does.
    if (!native.fakeDevices()) throw new DOMExceptionC('Permission denied', 'NotAllowedError');
    const ctl = read.controller ? controllers.get(read.controller) : null;
    if (ctl) {
      if (ctl.state !== 'unbound') throw new DOMExceptionC("The CaptureController is already bound to a capture.", 'InvalidStateError');
      ctl.state = 'pending';
    }
    try {
      const rawVideo = read.video === undefined ? true : read.video;
      let norm;
      if (!isObj(rawVideo)) {
        if (!rawVideo) throw new TypeErrorC("Failed to execute 'getDisplayMedia' on 'MediaDevices': Video cannot be disabled for a display capture.");
        norm = { set: {}, advanced: [], raw: {} };
      } else {
        norm = parseConstraints(rawVideo, 'video', DISPLAY_PROPS);
        norm.raw = rawVideo;
      }
      if (norm.advanced.length) throw new TypeErrorC("Failed to execute 'getDisplayMedia' on 'MediaDevices': Advanced constraints are not allowed for a display capture.");
      for (const name of ['width', 'height', 'frameRate']) {
        const c = norm.set[name];
        if (c && (c.min !== undefined || c.exact !== undefined)) {
          throw new TypeErrorC(`Failed to execute 'getDisplayMedia' on 'MediaDevices': Constraints min and exact are not allowed for '${name}' of a display capture.`);
        }
      }
      // The surface type: asked for by displaySurface, else the tab itself.
      let surface = 'browser';
      const want = norm.set.displaySurface;
      const wanted = want ? (want.exact || want.ideal || []).filter((x) => SURFACES.includes(x)) : [];
      if (read.monitorTypeSurfaces === 'exclude' && want && (want.exact || want.ideal || []).includes('monitor')) {
        throw new TypeErrorC("Failed to execute 'getDisplayMedia' on 'MediaDevices': A monitor was requested while monitor surfaces are excluded.");
      }
      if (want && want.exact !== undefined && wanted.length === 0) throw overconstrained('displaySurface');
      if (wanted.length) surface = wanted[0];
      const source = displaySource(surface);
      const settings = source.initial(norm);
      const Cls = surface === 'browser' ? BrowserCaptureMediaStreamTrack : MediaStreamTrack;
      const track = createTrack(Cls, 'video', source, { constraints: copyConstraints(norm.raw), settings });
      const stream = new MediaStream();
      streams.get(stream).tracks.push(track);
      if (read.audio) {
        const audioSrc = displayAudioSource(surface, read.audio);
        const audioTrack = createTrack(MediaStreamTrack, 'audio', audioSrc, {
          constraints: isObj(read.audio) ? copyConstraints(read.audio) : {},
          settings: audioSrc.settings(),
        });
        streams.get(stream).tracks.push(audioTrack);
      }
      if (ctl) {
        ctl.track = track;
        ctl.surface = surface;
        // The window of opportunity to set the focus behavior: the task that got the stream.
        queueMicrotaskC(() => {
          ctl.state = 'active';
          ctl.opportunity = true;
          task(() => {
            ctl.opportunity = false;
          });
        });
      }
      return stream;
    } catch (e) {
      if (ctl) ctl.state = 'failed';
      throw e;
    }
  };

  // ---- Insertable streams: MediaStreamTrackProcessor, MediaStreamTrackGenerator -------------------
  // Processor: a ReadableStream of VideoFrame / AudioData pulled from a track. It pulls only while a read
  // is pending (no queue, no timer of its own while nobody reads), at the track's frame rate for video
  // and in 10 ms chunks for audio, and closes when the track ends.
  // Generator: a MediaStreamTrack whose frames are what its WritableStream is given: video frames reach
  // consumers (a <video> showing the track, a canvas, a processor) as bitmaps, audio samples as a
  // bounded buffer every reader of the track reads at its own position.
  const sleep = (ms) => new PromiseC((res) => setTimeoutC(res, ms));
  const linearResample = (channel, count) => {
    if (channel.length === count) return channel;
    const out = new Float32Array(count);
    const step = channel.length / count;
    for (let i = 0; i < count; i++) {
      const at = i * step;
      const j = MathC.floor(at);
      const f = at - j;
      out[i] = channel[j] * (1 - f) + channel[MathC.min(j + 1, channel.length - 1)] * f;
    }
    return out;
  };
  // A reader of an audio track's samples: read(count, rate) -> one Float32Array of `count` samples per channel
  // at `rate`, silence while the track is disabled, null while it has no samples (muted, ended). A source with
  // a `cursor()` gives each reader its own position, so several readers do not split its samples.
  const audioReader = (track) => {
    const st = tracks.get(track);
    const cursor = st.source.cursor ? st.source.cursor() : undefined;
    return (count, rate) => {
      if (st.readyState !== 'live' || st.muted || typeof st.source.pullAudio !== 'function') return null;
      const native = st.source.sampleRate || AUDIO_RATE;
      const need = native === rate ? count : MathC.max(1, MathC.ceil((count * native) / rate));
      const got = st.source.pullAudio(need, cursor);
      if (!got) return null;
      const out = native === rate ? got : got.map((ch) => linearResample(ch, count));
      if (!st.enabled) for (const ch of out) ch.fill(0);
      return out;
    };
  };
  const AUDIO_CHUNK_MS = 10;
  const trackEndWatchers = (st, f) => {
    (st.watchers || (st.watchers = [])).push(f);
  };
  const trackHandles = new WeakMap();
  class MediaStreamTrackHandle {
    constructor(track) {
      if (arguments.length < 1) throw new TypeErrorC("Failed to construct 'MediaStreamTrackHandle': 1 argument required, but only 0 present.");
      if (!isTrack(track)) throw new TypeErrorC("Failed to construct 'MediaStreamTrackHandle': parameter 1 is not of type 'MediaStreamTrack'.");
      trackHandles.set(this, { track, detached: false });
    }
  }
  idl(MediaStreamTrackHandle, 'MediaStreamTrackHandle');
  class MediaStreamTrackProcessor {
    constructor(init) {
      if (arguments.length < 1) throw new TypeErrorC("Failed to construct 'MediaStreamTrackProcessor': 1 argument required, but only 0 present.");
      if (!isObj(init)) throw new TypeErrorC("Failed to construct 'MediaStreamTrackProcessor': The provided value is not of type 'MediaStreamTrackProcessorInit'.");
      // Chrome also takes the track itself (the form Element Capture's tests use).
      if (isTrack(init) || trackHandles.has(init)) init = { track: init };
      let track = init.track;
      if (trackHandles.has(track)) track = trackHandles.get(track).track;
      else if (videoTrackGenerators.has(track)) track = videoTrackGenerators.get(track).track;
      if (!isTrack(track)) throw new TypeErrorC("Failed to construct 'MediaStreamTrackProcessor': Failed to read the 'track' property from 'MediaStreamTrackProcessorInit': The provided value is not of type 'MediaStreamTrack'.");
      let max = 1;
      if (init.maxBufferSize !== undefined) {
        const n = +init.maxBufferSize;
        if (!(n >= 0 && n <= 65535)) throw new TypeErrorC("Failed to construct 'MediaStreamTrackProcessor': Failed to read the 'maxBufferSize' property from 'MediaStreamTrackProcessorInit': Value is outside the 'unsigned short' value range.");
        max = MathC.max(1, MathC.trunc(n));
      }
      processors.set(this, { track, readable: null, maxBufferSize: max, discardedFrames: 0, totalFrames: 0 });
    }
    get readable() {
      const p = processors.get(this);
      if (!p) throw invocation('readable', 'MediaStreamTrackProcessor');
      if (!p.readable) p.readable = processorStream(tracks.get(p.track), p);
      return p.readable;
    }
    get discardedFrames() {
      const p = processors.get(this);
      if (!p) throw invocation('discardedFrames', 'MediaStreamTrackProcessor');
      return p.discardedFrames;
    }
    get totalFrames() {
      const p = processors.get(this);
      if (!p) throw invocation('totalFrames', 'MediaStreamTrackProcessor');
      return p.totalFrames;
    }
  }
  const processors = new WeakMap();
  idl(MediaStreamTrackProcessor, 'MediaStreamTrackProcessor');
  const processorStream = (st, proc) => {
    let ctrl = null;
    let done = false;
    const finish = () => {
      if (done) return;
      done = true;
      try {
        ctrl.close();
      } catch (e) {
        /* already closed or errored */
      }
    };
    trackEndWatchers(st, finish);
    const t0 = perfNow();
    let last = null;
    let reader = null;
    let seen = 0;
    const pullVideo = async () => {
      for (;;) {
        if (done) return;
        if (st.readyState !== 'live') return finish();
        const gap = 1000 / (st.settings.frameRate || st.source.frameRate || NATIVE_FPS);
        if (last !== null && perfNow() - last < gap) await sleep(MathC.max(1, last + gap - perfNow()));
        if (done) return;
        if (st.readyState !== 'live') return finish();
        let p = null;
        let frameTimestamp;
        if (st.muted || !st.enabled) {
          if (st.source.pullAfter) {
            const next = st.source.pullAfter(seen);
            if (next) {
              seen = next.seq;
              if (proc) { proc.totalFrames++; proc.discardedFrames++; }
            }
          }
        } else {
          if (st.source.pullAfter) {
            const next = st.source.pullAfter(seen);
            if (next) {
              seen = next.seq;
              frameTimestamp = next.timestamp;
              p = next.bitmap;
            }
          } else if (st.source.pullFrame) p = st.source.pullFrame(st.settings, st);
        }
        last = perfNow();
        if (!p) {
          // Nothing to show right now (muted, disabled, no frame written yet, a restricted element that is gone).
          await sleep(MathC.max(1, gap));
          continue;
        }
        let bitmap = null;
        try {
          bitmap = await p;
        } catch (e) {
          continue;
        }
        if (!bitmap) continue;
        const VF = globalThis.VideoFrame;
        let frame;
        try {
          const ts = frameTimestamp !== undefined ? frameTimestamp : MathC.round((perfNow() - t0) * 1000);
          frame = new VF(bitmap, { timestamp: ts });
        } finally {
          if (bitmap.close) bitmap.close();
        }
        if (done || st.readyState !== 'live') {
          frame.close();
          return finish();
        }
        if (proc) proc.totalFrames++;
        ctrl.enqueue(frame);
        return;
      }
    };
    const pullAudioChunk = async () => {
      if (reader === null) reader = audioReader(st.object);
      const rate = st.source.sampleRate || st.settings.sampleRate || AUDIO_RATE;
      const count = MathC.max(1, MathC.round((rate * AUDIO_CHUNK_MS) / 1000));
      for (;;) {
        if (done) return;
        if (st.readyState !== 'live') return finish();
        if (last !== null && perfNow() - last < AUDIO_CHUNK_MS) await sleep(MathC.max(1, last + AUDIO_CHUNK_MS - perfNow()));
        if (done) return;
        if (st.readyState !== 'live') return finish();
        last = perfNow();
        const planes = reader(count, rate);
        if (!planes || !planes.length) {
          await sleep(AUDIO_CHUNK_MS);
          continue;
        }
        const frames = planes[0].length;
        const data = new Float32Array(frames * planes.length);
        planes.forEach((ch, i) => data.set(ch, i * frames));
        ctrl.enqueue(new AudioData({
          format: 'f32-planar', sampleRate: rate, numberOfFrames: frames, numberOfChannels: planes.length,
          timestamp: MathC.round((perfNow() - t0) * 1000), data,
        }));
        return;
      }
    };
    return new ReadableStream({
      start(c) {
        ctrl = c;
        if (st.readyState !== 'live') finish();
      },
      pull() {
        return st.kind === 'video' ? pullVideo() : pullAudioChunk();
      },
      cancel() {
        done = true;
      },
    }, { highWaterMark: 0 });
  };

  const generators = new WeakMap(); // MediaStreamTrackGenerator -> { writable }
  const FRAME_LOG = 8;
  const STREAM_BUFFER_FRAMES = 96000;
  // The source of a generator track. Video: the last frames written (as bitmaps, closed as they age out);
  // audio: a bounded buffer of samples.
  const generatorSource = (kind) => {
    const source = {
      kind, label: '', tracks: new Set(), generated: true,
      capabilities: () => ({}),
      settings: () => ({}),
      frameRate: NATIVE_FPS,
    };
    if (kind === 'video') {
      source.log = [];
      source.seq = 0;
      // The latest frame, as its own bitmap.
      source.pullFrame = () => {
        const newest = source.log[source.log.length - 1];
        return newest ? createImageBitmap(newest.bitmap) : null;
      };
      // The frame written after sequence number `seen`, if any, as a bitmap of its own (a processor takes
      // every written frame once; a <video> or grabFrame() takes the newest).
      source.pullAfter = (seen) => {
        const next = source.log.find((e) => e.seq > seen);
        return next ? { seq: next.seq, bitmap: createImageBitmap(next.bitmap), timestamp: next.timestamp } : null;
      };
      source.stop = () => {
        for (const e of source.log.splice(0)) e.bitmap.close();
      };
    } else {
      source.sampleRate = AUDIO_RATE;
      source.chunks = [];
      source.head = 0;
      source.cursor = () => ({ pos: source.head });
      source.pullAudio = (count, cursor) => {
        const oldest = source.head - source.chunks.reduce((n, c) => n + c.channels[0].length, 0);
        if (cursor.pos < oldest) cursor.pos = oldest;
        const have = Math.min(count, source.head - cursor.pos);
        if (have <= 0) return null;
        const channels = source.chunks[0].channels.length;
        const out = [];
        for (let ch = 0; ch < channels; ch++) out.push(new Float32Array(count));
        let at = oldest;
        for (const c of source.chunks) {
          const len = c.channels[0].length;
          const from = MathC.max(cursor.pos, at);
          const to = MathC.min(cursor.pos + have, at + len);
          for (let ch = 0; ch < channels; ch++) {
            if (to > from) out[ch].set(c.channels[MathC.min(ch, c.channels.length - 1)].subarray(from - at, to - at), from - cursor.pos);
          }
          at += len;
        }
        cursor.pos += have;
        return out;
      };
    }
    return source;
  };
  class MediaStreamTrackGenerator extends MediaStreamTrack {
    constructor(init) {
      if (init === token) {
        // A clone (createTrack): the source and the writable are shared with the original.
        super(token);
        return;
      }
      if (arguments.length < 1) throw new TypeErrorC("Failed to construct 'MediaStreamTrackGenerator': 1 argument required, but only 0 present.");
      // The legacy constructor takes the kind itself or {kind}.
      const kind = typeof init === 'string' ? init : isObj(init) ? init.kind : undefined;
      if (kind !== 'audio' && kind !== 'video') {
        throw new TypeErrorC("Failed to construct 'MediaStreamTrackGenerator': The provided kind is not 'audio' or 'video'.");
      }
      super(token);
      const source = generatorSource(kind);
      registerTrack(this, MediaStreamTrackGenerator, kind, source, {});
      const st = tracks.get(this);
      const wrong = () => new TypeErrorC(`The chunk is not a ${kind === 'video' ? 'VideoFrame' : 'AudioData'}.`);
      generators.set(this, {
        writable: new WritableStream({
          async write(chunk) {
            const Want = kind === 'video' ? globalThis.VideoFrame : globalThis.AudioData;
            if (!isObj(chunk) || typeof Want !== 'function' || !(chunk instanceof Want)) throw wrong();
            try {
              if (st.readyState !== 'live') return;
              if (kind === 'video') {
                let bitmap;
                try {
                  bitmap = await createImageBitmap(chunk);
                } catch (e) {
                  const canvas = new OffscreenCanvas(MathC.max(1, chunk.displayWidth), MathC.max(1, chunk.displayHeight));
                  canvas.getContext('2d').drawImage(chunk, 0, 0);
                  bitmap = canvas.transferToImageBitmap();
                }
                const log = source.log;
                log.push({ seq: ++source.seq, bitmap, timestamp: chunk.timestamp });
                while (log.length > FRAME_LOG) log.shift().bitmap.close();
                st.settings = { width: bitmap.width, height: bitmap.height, aspectRatio: bitmap.height ? bitmap.width / bitmap.height : 0 };
              } else {
                const planes = chunk.numberOfChannels;
                const channels = [];
                for (let ch = 0; ch < planes; ch++) {
                  const plane = new Float32Array(chunk.numberOfFrames);
                  chunk.copyTo(plane, { planeIndex: ch, format: 'f32-planar' });
                  channels.push(plane);
                }
                if (source.chunks.length === 0) source.sampleRate = chunk.sampleRate;
                source.chunks.push({ channels });
                source.head += chunk.numberOfFrames;
                let total = source.chunks.reduce((n, c) => n + c.channels[0].length, 0);
                while (total > STREAM_BUFFER_FRAMES && source.chunks.length > 1) total -= source.chunks.shift().channels[0].length;
                st.settings = { sampleRate: source.sampleRate, channelCount: planes };
              }
            } finally {
              // The generator takes ownership of what is written.
              chunk.close();
            }
          },
        }),
      });
    }
    get writable() {
      const g = generators.get(this);
      if (!g) throw invocation('writable', 'MediaStreamTrackGenerator');
      return g.writable;
    }
  }
  idl(MediaStreamTrackGenerator, 'MediaStreamTrackGenerator');

  const videoTrackGenerators = new WeakMap();
  class VideoTrackGenerator {
    constructor() {
      const source = generatorSource('video');
      source.isGenerator = true;
      source.muted = false;
      const track = createTrack(MediaStreamTrack, 'video', source, {});
      const st = tracks.get(track);
      const writable = new WritableStream({
        async write(chunk) {
          const Want = globalThis.VideoFrame;
          if (!isObj(chunk) || typeof Want !== 'function' || !(chunk instanceof Want)) {
            throw new TypeErrorC('The chunk is not a VideoFrame.');
          }
          try {
            if (source.muted || (st.readyState !== 'live' && !source.sharedId)) return;
            let bitmap;
            try {
              bitmap = await createImageBitmap(chunk);
            } catch (e) {
              const canvas = new OffscreenCanvas(MathC.max(1, chunk.displayWidth), MathC.max(1, chunk.displayHeight));
              canvas.getContext('2d').drawImage(chunk, 0, 0);
              bitmap = canvas.transferToImageBitmap();
            }
            const log = source.log;
            log.push({ seq: ++source.seq, bitmap, timestamp: chunk.timestamp });
            while (log.length > FRAME_LOG) log.shift().bitmap.close();
            st.settings = { width: bitmap.width, height: bitmap.height, aspectRatio: bitmap.height ? bitmap.width / bitmap.height : 0 };
            if (source.sharedId) {
              native.setSourceSize(source.sharedId, bitmap.width, bitmap.height);
              pushSharedFrame(source, bitmap);
            }
          } finally {
            chunk.close();
          }
        },
      });
      const baseStop = source.stop;
      source.stop = () => {
        baseStop();
        native.closeWritable(writable);
      };
      videoTrackGenerators.set(this, { source, track, st, writable, muted: false });
    }
    get writable() {
      const g = videoTrackGenerators.get(this);
      if (!g) throw invocation('writable', 'VideoTrackGenerator');
      return g.writable;
    }
    get track() {
      const g = videoTrackGenerators.get(this);
      if (!g) throw invocation('track', 'VideoTrackGenerator');
      return g.track;
    }
    get muted() {
      const g = videoTrackGenerators.get(this);
      if (!g) throw invocation('muted', 'VideoTrackGenerator');
      return g.muted;
    }
    set muted(v) {
      const g = videoTrackGenerators.get(this);
      if (!g) throw invocation('muted', 'VideoTrackGenerator');
      const next = !!v;
      if (g.muted === next) return;
      g.muted = next;
      g.source.muted = next;
      if (g.source.sharedId) native.setSourceMuted(g.source.sharedId, next);
      for (const tr of g.source.tracks) setMuted(tr, next);
    }
  }
  idl(VideoTrackGenerator, 'VideoTrackGenerator');

  // ---- ImageCapture ---------------------------------------------------------------------------
  const captures = new WeakMap();
  const capturerOf = (c, what) => {
    const r = captures.get(c);
    if (!r) throw invocation(what, 'ImageCapture');
    return r;
  };
  const photoSupport = (st) => st.source && st.source.device && st.source.kind === 'video';
  class ImageCapture {
    constructor(track) {
      if (arguments.length < 1) throw new TypeErrorC("Failed to construct 'ImageCapture': 1 argument required, but only 0 present.");
      if (!isTrack(track)) throw new TypeErrorC("Failed to construct 'ImageCapture': parameter 1 is not of type 'MediaStreamTrack'.");
      const st = tracks.get(track);
      if (st.kind !== 'video') throw new DOMExceptionC("Failed to construct 'ImageCapture': The provided track is not a video track.", 'NotSupportedError');
      captures.set(this, { track });
    }
    get track() { return capturerOf(this, 'track').track; }
    grabFrame() {
      try {
        const st = tracks.get(capturerOf(this, 'grabFrame').track);
        if (st.readyState !== 'live') throw new DOMExceptionC('The associated Track is in an invalid state.', 'InvalidStateError');
        if (!st.enabled || st.muted) throw new DOMExceptionC('The associated Track is in an invalid state.', 'InvalidStateError');
        const frame = st.source.pullFrame ? st.source.pullFrame(st.settings, st) : null;
        if (!frame) throw new DOMExceptionC('Failed to grab a frame: the track has no frame yet.', 'UnknownError');
        return resolve(frame);
      } catch (e) {
        return reject(e);
      }
    }
    getPhotoCapabilities() {
      try {
        const st = tracks.get(capturerOf(this, 'getPhotoCapabilities').track);
        if (st.readyState !== 'live') throw new DOMExceptionC('The associated Track is in an invalid state.', 'InvalidStateError');
        return new PromiseC((res, rej) => task(() => {
          if (st.readyState !== 'live') {
            rej(new DOMExceptionC('The associated Track was stopped.', 'OperationError'));
            return;
          }
          if (!photoSupport(st)) {
            rej(new DOMExceptionC('Photo capabilities are not available for this track.', 'NotSupportedError'));
            return;
          }
          res({
            redEyeReduction: 'never',
            imageHeight: { min: 1, max: 2160, current: st.settings.height, step: 1 },
            imageWidth: { min: 1, max: 3840, current: st.settings.width, step: 1 },
            fillLightMode: ['off'],
          });
        }));
      } catch (e) {
        return reject(e);
      }
    }
    getPhotoSettings() {
      try {
        const st = tracks.get(capturerOf(this, 'getPhotoSettings').track);
        if (st.readyState !== 'live') throw new DOMExceptionC('The associated Track is in an invalid state.', 'InvalidStateError');
        return new PromiseC((res, rej) => task(() => {
          if (st.readyState !== 'live') {
            rej(new DOMExceptionC('The associated Track was stopped.', 'OperationError'));
            return;
          }
          // A generated track has no photo settings to report: an empty PhotoSettings (Chrome).
          if (st.source.generated) {
            res({});
            return;
          }
          if (!photoSupport(st)) {
            rej(new DOMExceptionC('Photo settings are not available for this track.', 'NotSupportedError'));
            return;
          }
          res({ fillLightMode: 'off', imageHeight: st.settings.height, imageWidth: st.settings.width, redEyeReduction: false });
        }));
      } catch (e) {
        return reject(e);
      }
    }
    takePhoto(photoSettings = undefined) {
      try {
        const st = tracks.get(capturerOf(this, 'takePhoto').track);
        if (photoSettings !== undefined && photoSettings !== null && !isObj(photoSettings)) {
          throw new TypeErrorC("Failed to execute 'takePhoto' on 'ImageCapture': The provided value is not of type 'PhotoSettings'.");
        }
        if (st.readyState !== 'live') throw new DOMExceptionC('The associated Track is in an invalid state.', 'InvalidStateError');
        // No camera behind a generated track: the platform cannot take the photo.
        if (st.source.generated) throw new DOMExceptionC('takePhoto() failed: the track has no photo source.', 'UnknownError');
        if (!photoSupport(st)) throw new DOMExceptionC('takePhoto() is not supported by this track.', 'NotSupportedError');
        const w = (photoSettings && photoSettings.imageWidth) || st.settings.width;
        const h = (photoSettings && photoSettings.imageHeight) || st.settings.height;
        return st.source.pullFrame({ width: w, height: h }).then((bitmap) => {
          const c = new OffscreenCanvas(bitmap.width, bitmap.height);
          c.getContext('2d').drawImage(bitmap, 0, 0);
          return c.convertToBlob({ type: 'image/png' });
        });
      } catch (e) {
        return reject(e);
      }
    }
  }
  idl(ImageCapture, 'ImageCapture');

  // ---- <video srcObject=MediaStream>: the element's frames -------------------------------------
  // While such an element plays (and until its first frame, which gives it its data), one frame of
  // the stream's first live video track is pulled per rendering update and handed to the element
  // (`native.setStreamFrame`): what screenshots, drawImage, createImageBitmap, VideoFrame and
  // requestVideoFrameCallback show. A muted track delivers none; a disabled one delivers black.
  const attached = new WeakMap(); // element -> { stream, have, busy, dead }
  const streamFrame = (stream) => {
    for (const t of streams.get(stream).tracks) {
      const st = tracks.get(t);
      if (st.kind !== 'video' || st.readyState !== 'live' || st.muted || !st.source.pullFrame) continue;
      if (!st.enabled) return blackFrame(st.settings.width || 1, st.settings.height || 1);
      const fps = st.settings.frameRate || (st.source.display ? DISPLAY_FPS : NATIVE_FPS);
      const now = fps > 0 ? perfNow() : 0;
      if (fps > 0 && st.lastPull !== undefined && now - st.lastPull < (1000 / fps) * 0.9) return null;
      const frame = st.source.pullFrame(st.settings, st);
      if (frame && fps > 0) st.lastPull = now;
      return frame;
    }
    return null;
  };
  let rgbaCanvas = null, rgbaCtx = null, rgbaW = 0, rgbaH = 0;
  const toRGBA = (bitmap) => {
    const w = bitmap.width;
    const h = bitmap.height;
    if (!w || !h) return null;
    if (!rgbaCanvas || rgbaW !== w || rgbaH !== h) {
      rgbaCanvas = new OffscreenCanvas(w, h);
      rgbaCtx = rgbaCanvas.getContext('2d', { willReadFrequently: true });
      rgbaW = w;
      rgbaH = h;
    }
    rgbaCtx.clearRect(0, 0, w, h);
    rgbaCtx.drawImage(bitmap, 0, 0);
    return rgbaCtx.getImageData(0, 0, w, h);
  };
  const pumpFrames = (el, rec) => {
    if (rec.busy || rec.dead) return;
    rec.busy = true;
    const win = (el.ownerDocument && el.ownerDocument.defaultView) || globalThis;
    const stop = () => {
      rec.busy = false;
    };
    const step = () => {
      let stream = null;
      try {
        stream = el.srcObject;
      } catch (e) {
        /* detached realm */
      }
      if (rec.dead || stream !== rec.stream || !native.active()) return stop();
      // Once it has shown a frame a paused element keeps it; play() resumes the pulls.
      if (rec.have && el.paused) return stop();
      let p = null;
      try {
        p = streamFrame(stream);
      } catch (e) {
        p = null;
      }
      if (!p) return win.requestAnimationFrame(step);
      p.then(
        (bitmap) => {
          try {
            const data = bitmap && toRGBA(bitmap);
            if (bitmap && bitmap.close) bitmap.close();
            if (data && !rec.dead && el.srcObject === rec.stream && native.setStreamFrame(el, data.width, data.height, data.data)) rec.have = true;
          } catch (e) {
            /* no frame this time */
          }
          win.requestAnimationFrame(step);
        },
        () => win.requestAnimationFrame(step),
      );
    };
    win.requestAnimationFrame(step);
  };
  const resumeFrames = (e) => {
    const rec = attached.get(e.currentTarget);
    if (rec && !rec.busy) pumpFrames(e.currentTarget, rec);
  };
  const elementStreams = new Set(); // active { el, stream, isVideo, fired, dead }
  const isStreamEndedForElement = (stream, isVideo) => {
    const info = streamInfo(stream);
    if (!info) return true;
    return isVideo ? (info[0] + info[1] === 0) : (info[0] === 0);
  };
  const checkElementStreams = () => {
    if (!elementStreams.size) return;
    for (const rec of elementStreams) {
      let cur = null;
      try {
        cur = rec.el.srcObject;
      } catch (e) {
        /* detached realm */
      }
      if (rec.dead || cur !== rec.stream || !native.active()) {
        elementStreams.delete(rec);
        continue;
      }
      if (!rec.fired && isStreamEndedForElement(rec.stream, rec.isVideo)) {
        rec.fired = true;
        elementStreams.delete(rec);
        native.endStreamElement(rec.el);
      }
    }
  };
  const attachElement = (el, stream, wantVideo = true) => {
    const old = attached.get(el);
    if (old) {
      old.dead = true;
      elementStreams.delete(old);
    }
    if (!isStream(stream)) {
      attached.delete(el);
      return;
    }
    if (!old) {
      el.addEventListener('play', resumeFrames);
      el.addEventListener('playing', resumeFrames);
    }
    const rec = { stream, el, isVideo: !!wantVideo, have: false, busy: false, fired: false, dead: false };
    attached.set(el, rec);
    elementStreams.add(rec);
    if (rec.isVideo) pumpFrames(el, rec);
  };

  // Info for HTMLMediaElement.srcObject (media.rs): [audio tracks, video tracks, width, height] of
  // a MediaStream's live tracks, or null for another object.
  const streamInfo = (obj) => {
    if (!isStream(obj)) return null;
    let audio = 0;
    let video = 0;
    let w = 0;
    let h = 0;
    for (const t of streams.get(obj).tracks) {
      const st = tracks.get(t);
      if (st.readyState !== 'live') continue;
      // A track whose source can never deliver data (a receiver without a transport) gives the element nothing.
      if (st.source.noData) continue;
      if (st.kind === 'audio') audio++;
      else {
        video++;
        if (!w) {
          w = st.settings.width || 0;
          h = st.settings.height || 0;
        }
      }
    }
    return [audio, video, w, h];
  };

  const sharedSourceOf = (kind, label, settingsObj, capsObj, sharedId, initW, initH, isDevice, isDisplay, muted, isGenerator) => {
    let w = initW || settingsObj.width || 640;
    let h = initH || settingsObj.height || 480;
    const source = {
      kind, label, tracks: new Set(), sharedId, muted: !!muted, isGenerator: !!isGenerator,
      device: isDevice ? { kind: kind === 'video' ? 'videoinput' : 'audioinput', label } : undefined,
      display: isDisplay,
      frameRate: settingsObj.frameRate || NATIVE_FPS,
      sampleRate: settingsObj.sampleRate || AUDIO_RATE,
      capabilities: () => O.assign({}, capsObj),
      settings: () => O.assign({}, settingsObj),
    };
    if (kind === 'video') {
      source.pullFrame = (s) => {
        const f = native.getSourceFrame(sharedId);
        if (f && f.width && f.height && f.data) {
          w = f.width;
          h = f.height;
          settingsObj.width = f.width;
          settingsObj.height = f.height;
          const c = new OffscreenCanvas(f.width, f.height);
          const ctx = c.getContext('2d');
          ctx.putImageData(new ImageData(new Uint8ClampedArray(f.data), f.width, f.height), 0, 0);
          return resolve(c.transferToImageBitmap());
        }
        if (isGenerator) return null;
        const fw = (s && s.width) || w;
        const fh = (s && s.height) || h;
        const c = new OffscreenCanvas(MathC.max(1, fw), MathC.max(1, fh));
        const ctx = c.getContext('2d');
        ctx.fillStyle = '#204060';
        ctx.fillRect(0, 0, c.width, c.height);
        return resolve(c.transferToImageBitmap());
      };
    } else {
      let pos = 0;
      source.cursor = () => ({ pos });
      source.pullAudio = (count) => {
        const channels = settingsObj.channelCount || 1;
        const data = new Float32Array(count);
        pos += count;
        const out = [];
        for (let c = 0; c < channels; c++) out.push(c === 0 ? data : data.slice());
        return out;
      };
    }
    return source;
  };
  const exportTrack = (value, mode) => {
    let isHandle = false;
    if (isObj(value) && trackHandles.has(value)) {
      const h = trackHandles.get(value);
      if (h.detached) throw new DOMExceptionC('MediaStreamTrackHandle is already detached.', 'DataCloneError');
      if (mode === 'probe') return true;
      if (mode === 'detach') {
        h.detached = true;
        return true;
      }
      isHandle = true;
      value = h.track;
    }
    if (!isTrack(value)) return null;
    const st = tracks.get(value);
    if (!isHandle && st.detached) throw new DOMExceptionC('MediaStreamTrack is already detached.', 'DataCloneError');
    if (mode === 'probe') return true;
    if (mode === 'detach') {
      st.detached = true;
      flushStats(st);
      st.readyState = 'ended';
      st.source.tracks.delete(st);
      unsubscribeTrack(st);
      if (st.watchers) for (const f of st.watchers.splice(0)) f();
      return true;
    }
    const sharedId = ensureSharedSource(st.source, st);
    const meta = JSON.stringify({
      isHandle,
      id: st.id,
      kind: st.kind,
      label: st.label,
      enabled: st.enabled,
      muted: st.muted,
      readyState: st.readyState,
      contentHint: st.contentHint,
      constraints: st.constraints,
      settings: st.source.settings ? O.assign({}, st.source.settings(), st.settings) : st.settings,
      capabilities: st.source.capabilities(),
      isDevice: !!st.source.device,
      isDisplay: !!st.source.display,
      isGenerator: !!(st.source.isGenerator || st.source.senderTrack !== undefined),
    });
    return [meta, sharedId, st.readyState === 'live'];
  };
  const importTrack = (metaJson, sharedId, sourceMuted, sourceEnded, w, h) => {
    const m = JSON.parse(metaJson);
    const ended = m.readyState === 'ended' || !!sourceEnded;
    const muted = ended ? m.muted : (m.muted || !!sourceMuted);
    const source = sharedSourceOf(m.kind, m.label, m.settings, m.capabilities, sharedId, w, h, m.isDevice, m.isDisplay, sourceMuted, m.isGenerator);
    const track = createTrack(MediaStreamTrack, m.kind, source, {
      id: m.id,
      label: m.label,
      enabled: m.enabled,
      muted,
      ended,
      constraints: m.constraints,
      settings: m.settings,
      contentHint: m.contentHint,
    });
    return m.isHandle ? new MediaStreamTrackHandle(track) : track;
  };

  return {
    // For rtc_peer_connection.js (first in the list so that other lanes' additions at the end do not touch it):
    // remote tracks and streams are made and changed by the user agent.
    isTrack, isStream, makeStream: (id) => { const s = new MediaStream(); streams.get(s).id = id; return s; },
    uaAddTrack, uaRemoveTrack,
    endTrackByUA: (track) => { const st = tracks.get(track); if (st) endTrack(st, false); },
    setTrackMuted: (track, muted) => { const st = tracks.get(track); if (st) setMuted(st, muted); },
    MediaStream, MediaStreamTrack, MediaStreamTrackEvent, CanvasCaptureMediaStreamTrack, OverconstrainedError,
    MediaStreamTrackVideoStats, MediaStreamTrackAudioStats,
    MediaDeviceInfo, DeviceChangeEvent, InputDeviceInfo, ImageCapture,
    CaptureController, CapturedMouseEvent, CropTarget, RestrictionTarget, BrowserCaptureMediaStreamTrack, getDisplayMedia,
    MediaStreamTrackProcessor, MediaStreamTrackGenerator, MediaStreamTrackHandle, VideoTrackGenerator,
    exportTrack, importTrack,
    captureCanvas, captureElement, getUserMedia, enumerate, selectAudioOutput, supportedConstraints, streamInfo, attachElement,
    makeTrack, trackSource, outputDeviceIds, mediaSinkId, mediaSetSinkId,
  };
});
