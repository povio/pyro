// `guard(value)` is native: whether `value` is an ordinary object. With a
// mode it is `host(value, mode, extra)`: mode 0 clones a serializable host
// object (Blob, File, FileList, encoded media chunk or AudioData) into this realm
// or returns undefined; extra signals serialization for storage. Mode 1
// prepares the transfer of a transferable one (a MessagePort: its new port
// here, undefined if the value is not transferable, DataCloneError if it is
// detached); mode 2 completes the transfer prepared for `value` as `extra`;
// mode 3 copies a platform object made in JS (CryptoKey, which is cluster-bound:
// a receiver that is not a secure context refuses it) or returns undefined;
// mode 4 is unused here; mode 5 prepares the transfer of a stream ([its new
// stream here, the new ports it reads or writes], undefined if the value is
// not a stream, DataCloneError if it is locked) and mode 6 completes it (the
// original is piped through a channel whose other ports become `extra`'s);
// mode 8 prepares the transfer of an ImageBitmap or OffscreenCanvas (its copy
// here, undefined for anything else, DataCloneError if it is detached) and
// mode 9 detaches the original. Mode 3 also copies an ImageBitmap.
// Mode 12 prepares transfer of AudioData, mode 13 revalidates that it is
// still open, and mode 14 closes the sender after successful serialization.
// Mode 25 is `structuredClone` called with another realm's global as `this`: `[copy]`
// made by that realm's clone, or undefined when `this` is not another realm's global.
((guard, fail, DOMExceptionC, wasmModules, pristine) => {
    const host = (value, mode, extra, attachment) => guard(value, mode, extra, attachment);
    const O = Object, A = Array, M = Map, S = Set, D = Date, R = RegExp, TE = TypeError;
    const AB = ArrayBuffer, U8 = Uint8Array, DV = DataView;
    const errors = {Error, EvalError, RangeError, ReferenceError, SyntaxError, TypeError, URIError};
    const apply = Reflect.apply, keys = O.keys, descriptor = O.getOwnPropertyDescriptor;
    const prototype = O.getPrototypeOf, define = O.defineProperty, create = O.create;
    const OProto = O.prototype, AProto = A.prototype;
    const bindCall = (pristine && pristine[0]) || Function.prototype.call.bind.bind(Function.prototype.call);
    const propIsEnum = (pristine && pristine[1]) || bindCall(OProto.propertyIsEnumerable);
    const tag = Symbol.toStringTag, iteratorKey = Symbol.iterator, objectTag = bindCall(OProto.toString);
    const stringSlice = bindCall(String.prototype.slice);
    const arrayIsArray = A.isArray, isView = AB.isView;
    const mapGet = bindCall(M.prototype.get), mapSet = bindCall(M.prototype.set), mapHas = bindCall(M.prototype.has);
    const mapEntries = bindCall(M.prototype.entries), mapNext = bindCall(prototype(new M().entries()).next);
    const setValues = bindCall(S.prototype.values), setNext = bindCall(prototype(new S().values()).next), setAdd = bindCall(S.prototype.add);
    const dateTime = bindCall(D.prototype.getTime), regexpSource = bindCall(descriptor(R.prototype, 'source').get);
    const flags = ['hasIndices','global','ignoreCase','multiline','dotAll','unicode','unicodeSets','sticky'];
    const flagLetters = ['d','g','i','m','s','u','v','y'];
    const flagGetters = flags.map(name => { const g = descriptor(R.prototype, name)?.get; return g ? bindCall(g) : undefined; });
    const getter = (proto, key) => { const g = descriptor(proto, key)?.get; return g ? bindCall(g) : undefined; };
    const abLength = getter(AB.prototype, 'byteLength'), abResizable = getter(AB.prototype, 'resizable');
    const abMax = getter(AB.prototype, 'maxByteLength'), abTransfer = AB.prototype.transfer ? bindCall(AB.prototype.transfer) : undefined;
    const domName = getter(DOMExceptionC.prototype, 'name'), domMessage = getter(DOMExceptionC.prototype, 'message');
    // QuotaExceededError's accessors, captured now like the DOMException ones: a page that replaces the global
    // (or the accessors) later does not change what a clone reads.
    const QEEC = globalThis.QuotaExceededError;
    const qeeQuota = QEEC && getter(QEEC.prototype, 'quota'), qeeRequested = QEEC && getter(QEEC.prototype, 'requested');
    const dvBuffer = getter(DV.prototype, 'buffer'), dvOffset = getter(DV.prototype, 'byteOffset');
    const dvLength = getter(DV.prototype, 'byteLength');
    const typedProto = prototype(U8.prototype), typedName = getter(typedProto, tag);
    const typedBuffer = getter(typedProto, 'buffer'), typedOffset = getter(typedProto, 'byteOffset');
    const typedLength = getter(typedProto, 'length'), typedValues = bindCall(typedProto.values);
    const byteSet = bindCall(U8.prototype.set);
    const typed = {Int8Array, Uint8Array, Uint8ClampedArray, Int16Array, Uint16Array,
        Int32Array, Uint32Array, Float32Array, Float64Array, BigInt64Array, BigUint64Array};
    if (typeof Float16Array === 'function') typed.Float16Array = Float16Array;
    const boxed = {Boolean: bindCall(Boolean.prototype.valueOf), Number: bindCall(Number.prototype.valueOf),
        String: bindCall(String.prototype.valueOf), BigInt: bindCall(BigInt.prototype.valueOf)};
    // A view whose length tracks its resizable buffer's (built without a length) serializes so.
    // ECMAScript has no getter for that: a view ending at its buffer's end is probed by growing
    // the buffer by up to 8 bytes and back (at its maximum, it counts as tracking).
    const abResize = AB.prototype.resize ? bindCall(AB.prototype.resize) : undefined;
    const typedByteLength = getter(typedProto, 'byteLength');
    function tracksLength(view, buffer, offset, viewBytes) {
        if (objectTag(buffer) !== '[object ArrayBuffer]' || !abResizable(buffer)) return false;
        const length = abLength(buffer), before = viewBytes(view);
        const room = abMax(buffer) - length;
        if (length - offset - before >= 8 || length - offset - before < 0) return false;
        if (room <= 0) return true;
        abResize(buffer, length + (room < 8 ? room : 8));
        const grew = viewBytes(view) !== before;
        abResize(buffer, length);
        return grew;
    }

    const dataDesc = { __proto__: null, value: undefined, enumerable: true, writable: true, configurable: true };
    const hideDesc = { __proto__: null, value: undefined, writable: true, configurable: true };
    const put = (object, key, value) => {
        dataDesc.value = value;
        try { define(object, key, dataDesc); } finally { dataDesc.value = undefined; }
    };
    const hide = (object, key, value) => {
        hideDesc.value = value;
        try { define(object, key, hideDesc); } finally { hideDesc.value = undefined; }
    };
    const own = (object, key) => { const d = descriptor(object, key); return d && descriptor(d, 'value') ? d : undefined; };
    // Data properties an Error keeps (its own `stack`, as Chrome does).
    function errorParts(source, result) {
        const stack = own(source, 'stack');
        if (stack && typeof stack.value === 'string') hide(result, 'stack', stack.value);
        return result;
    }
    // `ports` (internal callers) receives the transferred MessagePorts' new ports.
    // `keep` (worker_wire.js) lists MessagePorts and streams, already
    // validated, that stay themselves in the copy: the cross-VM format
    // transfers them afterwards. `streams` (internal callers) receives the
    // transferred streams' new streams, `resources` the transferred
    // canvas objects' and AudioData frames' copies.
    // A VideoFrame's copy (`new VideoFrame(frame)` shares the frame's resource); DataCloneError
    // for a closed frame.
    let videoFrameClass;
    function videoFrameCopy(frame, clusterBound) {
        // The module's own VideoFrame (not the page-replaceable global); undefined where it is not exposed.
        const VF = videoFrameClass ??= host(undefined, 22);
        if (typeof VF !== 'function') fail('Object type is not supported');
        let copy;
        try { copy = new VF(frame); } catch (_) {
            // Another realm's frame (a window method runs in its window's realm): its pixels are copied across,
            // within the agent cluster; undefined when it is no frame, DataCloneError when it is closed.
            copy = host(frame, 20);
            if (copy === undefined) fail('A VideoFrame is closed and could not be cloned');
            return copy;
        }
        // Only an agent of this cluster may read the pixels: the message stays serialized until delivery.
        if (clusterBound) host(copy, 19, clusterBound);
        return copy;
    }
    function clone(value, options, ports, keep, streams, resources, forStorage = false, clusterBound) {
        const memory = new M(), buffers = [], moved = [];
        let piped, detached, audio, deferred, closing;
        if (keep) for (let i = 0; i < keep.length; ++i) mapSet(memory, keep[i], keep[i]);
        if (options != null) {
            if (typeof options !== 'object' && typeof options !== 'function')
                throw new TE('structuredClone options must be an object');
            const transfer = options.transfer;
            if (transfer !== undefined) {
                if (transfer == null || typeof transfer[iteratorKey] !== 'function')
                    throw new TE('transfer must be iterable');
                const list = [];
                for (const entry of transfer) {
                    if (entry === null || (typeof entry !== 'object' && typeof entry !== 'function'))
                        throw new TE('transfer entries must be objects');
                    put(list, list.length, entry);
                }
                // Nothing is detached unless the whole value clones.
                const listed = new M();
                // HTML checks that no listed object is detached only once the value is serialized:
                // a getter's exception comes first. A DataCloneError of an already detached entry
                // waits until then.
                const later = (f) => {
                    try { return f(); } catch (e) {
                        if (!e || e.name !== 'DataCloneError') throw e;
                        if (!deferred) deferred = e;
                        return null;
                    }
                };
                for (let i = 0; i < list.length; ++i) {
                    const entry = list[i];
                    if (mapHas(listed, entry)) fail('An object is listed twice in the transfer list');
                    mapSet(listed, entry, true);
                    let length = -1;
                    try { length = abLength(entry); } catch (_) {}
                    if (length >= 0) {
                        let live = true;
                        try { new U8(entry); } catch (_) { live = false; }
                        if (!live) {
                            later(() => fail('An ArrayBuffer is detached and could not be transferred'));
                            continue;
                        }
                        if (!abTransfer) fail('ArrayBuffer transfer is not available', true);
                        put(buffers, buffers.length, entry);
                        continue;
                    }
                    const ordinary = guard(entry);
                    const port = ordinary ? undefined : later(() => host(entry, 1));
                    if (port === null) continue;
                    if (port === undefined) {
                        if (!ordinary) {
                            const frame = later(() => host(entry, 12, clusterBound));
                            if (frame === null) continue;
                            if (frame !== undefined) {
                                mapSet(memory, entry, frame);
                                if (!audio) audio = [];
                                put(audio, audio.length, entry);
                                put(audio, audio.length, frame);
                                continue;
                            }
                        }
                        // A VideoFrame (video_frame.js): a frame sharing its resource, the
                        // original closed once the whole value cloned.
                        if (ordinary && objectTag(entry) === '[object VideoFrame]') {
                            const frame = later(() => videoFrameCopy(entry, clusterBound));
                            if (frame === null) continue;
                            mapSet(memory, entry, frame);
                            if (!closing) closing = [];
                            put(closing, closing.length, entry);
                            continue;
                        }
                        // An ImageBitmap or OffscreenCanvas: its copy, the
                        // original detached once the whole value cloned.
                        const canvas = later(() => host(entry, 8, clusterBound));
                        if (canvas === null) continue;
                        if (canvas !== undefined) {
                            mapSet(memory, entry, canvas);
                            if (!detached) detached = [];
                            put(detached, detached.length, entry);
                            put(detached, detached.length, canvas);
                            continue;
                        }
                        // A stream: its new stream, over new ports that the
                        // original is piped into once the whole value cloned.
                        const stream = ordinary ? host(entry, 5) : undefined;
                        if (stream !== undefined) {
                            mapSet(memory, entry, stream[0]);
                            if (!piped) piped = [];
                            put(piped, piped.length, entry);
                            put(piped, piped.length, stream);
                            continue;
                        }
                        const dcCheck = later(() => host(entry, 26));
                        if (dcCheck === null) continue;
                        if (dcCheck === 'DC') {
                            const prep = later(() => host(entry, 27));
                            if (prep === null) continue;
                            if (prep !== undefined) {
                                const newDc = host([prep[0], prep[1]], 28);
                                mapSet(memory, entry, newDc);
                                continue;
                            }
                        }
                        fail('Value is not transferable');
                    }
                    mapSet(memory, entry, port);
                    put(moved, moved.length, entry);
                    put(moved, moved.length, port);
                }
            }
        }
        let nodes = 0, bytes = 0;
        const oProtoClean = prototype(OProto) === null && !descriptor(OProto, tag);
        const remember = (source, copy) => { mapSet(memory, source, copy); return copy; };
        function copy(source, depth) {
            const type = typeof source;
            if (type === 'symbol' || type === 'function') fail('Value is not cloneable');
            if (source === null || type !== 'object') return source;
            const seen = mapGet(memory, source);
            if (seen !== undefined) return seen;
            if (!guard(source)) {
                const copy = host(source, 0, forStorage, clusterBound);
                if (copy === undefined) fail('Proxy and host objects are not cloneable');
                return remember(source, copy);
            }
            let array;
            try { array = arrayIsArray(source); } catch (_) { fail('Revoked proxy is not cloneable'); }
            if (++nodes > 65536 || depth > 512) fail('Clone graph limit exceeded', true);
            let result;
            if (array) {
                result = remember(source, new A(source.length));
            } else if (isView(source)) {
                const name = typedName(source);
                if (name !== undefined) {
                    try { typedValues(source); } catch (_) { fail('Invalid typed array'); }
                    const original = typedBuffer(source), offset = typedOffset(source);
                    const length = typedLength(source);
                    // Before the buffer is copied (or transferred and detached).
                    const tracking = tracksLength(source, original, offset, typedByteLength);
                    const buffer = copy(original, depth + 1);
                    result = tracking ? new typed[name](buffer, offset) : new typed[name](buffer, offset, length);
                } else {
                    let buffer, offset, length;
                    try {
                        buffer = dvBuffer(source); offset = dvOffset(source); length = dvLength(source);
                    } catch (_) { fail('Invalid DataView'); }
                    const tracking = tracksLength(source, buffer, offset, dvLength);
                    result = tracking ? new DV(copy(buffer, depth + 1), offset) : new DV(copy(buffer, depth + 1), offset, length);
                }
                return remember(source, result);
            } else {
                // Fast path for plain objects whose prototype is Object.prototype (or null)
                // and have no Symbol.toStringTag. Avoids extra guard() FFI calls and prototype walks.
                const proto = prototype(source);
                let kind;
                if ((proto === OProto && oProtoClean) || proto === null) {
                    if (!(tag in source)) {
                        kind = objectTag(source);
                    } else {
                        const ownTag = descriptor(source, tag);
                        if (ownTag && !descriptor(ownTag, 'get') && !descriptor(ownTag, 'set')) {
                            kind = '[object Object]';
                        } else {
                            fail('Custom object tags are not supported', true);
                        }
                    }
                } else {
                    // Do not run Symbol.toStringTag getters or proxy prototype traps.
                    // Ordinary records with custom tags are outside this bounded subset.
                    let prototypeDepth = 0, plainTagged = false;
                    for (let p = source; p !== null; p = prototype(p)) {
                        if (++prototypeDepth > 512) fail('Clone prototype depth limit exceeded', true);
                        if (p !== source && !(p === OProto && oProtoClean) && !guard(p))
                            fail('Proxy or host prototype is not supported', true);
                        const ownTag = descriptor(p, tag);
                        if (ownTag && (p === source || descriptor(ownTag, 'get') || descriptor(ownTag, 'set'))) {
                            if (p === source && !descriptor(ownTag, 'get') && !descriptor(ownTag, 'set') &&
                                (proto === null || (guard(proto) && prototype(proto) === null))) { plainTagged = true; continue; }
                            fail('Custom object tags are not supported', true);
                        }
                    }
                    kind = plainTagged ? '[object Object]' : objectTag(source);
                }
                if (kind === '[object Object]') {
                    result = remember(source, create(OProto));
                } else {
                // Modules and shared buffers cannot be serialized for storage.
                // Apply this at the point of traversal, before any general clone support.
                if (forStorage && (kind === '[object WebAssembly.Module]' || kind === '[object SharedArrayBuffer]'))
                    fail('Object cannot be serialized for storage');
                if (kind === '[object SharedArrayBuffer]') {
                    if (!globalThis.crossOriginIsolated)
                        fail('SharedArrayBuffer cannot be cloned without cross-origin isolation');
                    if (typeof clusterBound === 'object' && clusterBound !== null) put(clusterBound, 1, true);
                    return remember(source, host(source, 32));
                }
                if (kind === '[object WebAssembly.Memory]') {
                    if (objectTag(source.buffer) !== '[object SharedArrayBuffer]')
                        fail('Object type is not supported');
                    if (forStorage)
                        fail('Object cannot be serialized for storage');
                    if (!globalThis.crossOriginIsolated)
                        fail('Shared WebAssembly.Memory cannot be cloned without cross-origin isolation');
                    if (typeof clusterBound === 'object' && clusterBound !== null) put(clusterBound, 1, true);
                    return remember(source, source);
                }
                // A WebAssembly.Module is serializable within its agent cluster (HTML "serializable
                // objects"): the copy is a new module of the same bytes. The message then stays
                // serialized until it is delivered (`clusterBound`), where deserializing it checks
                // that the receiver is in the sender's cluster (else `messageerror`).
                if (kind === '[object WebAssembly.Module]') {
                    let moduleBytes = wasmModules === undefined ? undefined : wasmModules.bytesOf(source);
                    // (A module of the poster's realm, when this runs in the receiver's.)
                    if (moduleBytes === undefined) moduleBytes = host(source, 24);
                    if (moduleBytes === undefined) fail('Object type is not supported');
                    // (Counted with the buffers: the copy holds the bytes again.)
                    bytes += moduleBytes.length;
                    if (bytes > 64 * 1024 * 1024) fail('Clone buffer limit exceeded', true);
                    if (typeof clusterBound === 'object' && clusterBound !== null) put(clusterBound, 0, true);
                    return remember(source, wasmModules.make(new U8(moduleBytes)));
                }
                if (kind === '[object Date]') return remember(source, new D(dateTime(source)));
                if (kind === '[object RegExp]') {
                    let text = '';
                    for (let i=0; i<flags.length; ++i)
                        if (flagGetters[i] && flagGetters[i](source)) text += flagLetters[i];
                    return remember(source, new R(regexpSource(source), text));
                }
                if (kind === '[object Error]') {
                    // HTML: the name if it is a standard one, the own data
                    // `message`, and (as Chrome) the own data `cause`.
                    const name = source.name, message = own(source, 'message');
                    const C = typeof name === 'string' && descriptor(errors, name) ? errors[name] : Error;
                    result = remember(source, message ? new C(`${message.value}`) : new C());
                    const cause = own(source, 'cause');
                    if (cause) hide(result, 'cause', copy(cause.value, depth + 1));
                    return errorParts(source, result);
                }
                if (kind === '[object DOMException]') {
                    // Only a real DOMException: its slots are read by this realm's own accessors, or (the second pass of
                    // a cross-realm postMessage, which clones the poster's copy into the receiver) by the poster
                    // realm's own accessors, through the host. A `Symbol.toStringTag` does not make one.
                    const parts = domParts(source) || host(source, 23);
                    if (!parts) fail('Object type is not supported');
                    const name = parts[0], message = parts[1];
                    return errorParts(source, remember(source, new DOMExceptionC(message, name)));
                }
                // A QuotaExceededError (a DOMException subclass) is serializable with its message,
                // quota and requested (HTML; WPT structuredclone_0).
                if (kind === '[object QuotaExceededError]') {
                    const parts = qeeParts(source) || host(source, 31);
                    if (!parts) fail('Object type is not supported');
                    const message = parts[0], quota = parts[1], requested = parts[2];
                    const options = {};
                    if (quota !== null) options.quota = quota;
                    if (requested !== null) options.requested = requested;
                    return errorParts(source, remember(source, new QEEC(message, options)));
                }
                if (kind === '[object ArrayBuffer]') {
                    let length, view;
                    try { length = abLength(source); view = new U8(source); }
                    catch (_) { fail('Detached or invalid ArrayBuffer'); }
                    bytes += length;
                    if (bytes > 64 * 1024 * 1024) fail('Clone buffer limit exceeded', true);
                    result = abResizable && abResizable(source)
                        ? new AB(length, {maxByteLength: abMax(source)}) : new AB(length);
                    byteSet(new U8(result), view);
                    return remember(source, result);
                }
                if (kind === '[object Map]' || kind === '[object Set]') {
                    const map = kind === '[object Map]';
                    result = remember(source, map ? new M() : new S());
                    // Snapshot entries before user getters in descendants can mutate the source.
                    const entries = [], iterator = map ? mapEntries(source) : setValues(source);
                    for (;;) {
                        const next = map ? mapNext(iterator) : setNext(iterator);
                        if (next.done) break;
                        if (entries.length >= 65536) fail('Clone collection limit exceeded', true);
                        put(entries, entries.length, next.value);
                    }
                    for (let i=0; i<entries.length; ++i) {
                        const entry = entries[i];
                        if (map) mapSet(result, copy(entry[0], depth+1), copy(entry[1], depth+1));
                        else setAdd(result, copy(entry, depth+1));
                    }
                    return result;
                }
                if (kind === '[object DOMPoint]' || kind === '[object DOMPointReadOnly]' ||
                    kind === '[object DOMRect]' || kind === '[object DOMRectReadOnly]' ||
                    kind === '[object DOMMatrix]' || kind === '[object DOMMatrixReadOnly]' || kind === '[object DOMQuad]') {
                    const parts = host(source, 10);
                    if (!parts) fail('Object type is not supported');
                    // Quad points participate in the outer graph's identity map.
                    const slots = parts[0] === 'DOMQuad' ? copy(parts[1], depth + 1) : parts[1];
                    return remember(source, host(parts[0], 11, slots));
                }
                // A VideoFrame is serializable (not for storage): a frame sharing its resource.
                if (kind === '[object VideoFrame]') {
                    if (forStorage) fail('Object cannot be serialized for storage');
                    return remember(source, videoFrameCopy(source, clusterBound));
                }
                if (kind === '[object RTCEncodedVideoFrame]' || kind === '[object RTCEncodedAudioFrame]') {
                    if (forStorage) fail('Object cannot be serialized for storage');
                    const expectedName = kind === '[object RTCEncodedVideoFrame]' ? 'RTCEncodedVideoFrame' : 'RTCEncodedAudioFrame';
                    const Ctor = (typeof source.constructor === 'function' && source.constructor.name === expectedName)
                        ? source.constructor
                        : globalThis[expectedName];
                    if (typeof Ctor !== 'function') fail('Object type is not supported');
                    const d = source.data;
                    try { abLength(d); new U8(d); } catch (_) { fail('Encoded frame data is detached'); }
                    const copiedData = copy(d, depth + 1);
                    const copiedMeta = copy(source.getMetadata(), depth + 1);
                    const out = typeof Ctor.__fromWire === 'function'
                        ? (expectedName === 'RTCEncodedVideoFrame' ? Ctor.__fromWire(source.type, copiedData, copiedMeta) : Ctor.__fromWire(copiedData, copiedMeta))
                        : new Ctor(source);
                    return remember(source, out);
                }
                if (kind === '[object ImageData]') {
                    // Serializable: width, height, color space and a copy of the pixels, read
                    // through the interface's own getters (the realm's ImageData).
                    const IDC = globalThis.ImageData, P = IDC && IDC.prototype;
                    let width, height, data, colorSpace, pixelFormat;
                    const read = (proto) => {
                        const get = (k) => apply(descriptor(proto, k).get, source, []);
                        width = get('width'); height = get('height'); data = get('data'); colorSpace = get('colorSpace'); pixelFormat = get('pixelFormat');
                    };
                    try { read(P); }
                    catch (_) {
                        // An ImageData of another realm (a parent's, cloned into an iframe by its
                        // history.pushState): this realm's getters reject it (illegal invocation),
                        // so use the ImageData prototype the object itself inherits.
                        try {
                            let proto = prototype(source);
                            while (proto !== null && !descriptor(proto, 'width')?.get) proto = prototype(proto);
                            if (proto === null) throw 0;
                            read(proto);
                        } catch (_) { fail('Object type is not supported'); }
                    }
                    bytes += data.length;
                    if (bytes > 64 * 1024 * 1024) fail('Clone buffer limit exceeded', true);
                    return remember(source, new IDC(copy(data, depth + 1), width, height, {colorSpace, pixelFormat}));
                }
                if (kind === '[object RTCCertificate]') {
                    const parts = host(source, 29);
                    if (!parts) fail('Object type is not supported');
                    const out = host(parts, 30);
                    if (!out) fail('Object type is not supported');
                    return remember(source, out);
                }
                const name = stringSlice(kind, 8, -1);
                if (descriptor(boxed, name)) return remember(source, O(boxed[name](source)));
                const platformCopy = host(source, 3, forStorage, clusterBound);
                if (platformCopy !== undefined) return remember(source, platformCopy);
                fail('Object type is not supported');
                }
            }
            const names = keys(source);
            if (names.length > 65536) fail('Clone property limit exceeded', true);
            for (let i=0; i<names.length; ++i) {
                const key = names[i];
                if (propIsEnum(source, key)) {
                    const val = source[key];
                    const t = typeof val;
                    if (val === null || (t !== 'object' && t !== 'function' && t !== 'symbol')) {
                        put(result, key, val);
                    } else {
                        put(result, key, copy(val, depth + 1));
                    }
                }
            }
            return result;
        }
        const result = copy(value, 0);
        if (deferred) throw deferred;
        // A getter may have detached a listed buffer, ImageBitmap or OffscreenCanvas meanwhile.
        for (let i = 0; i < buffers.length; ++i) {
            try { new U8(buffers[i]); } catch (_) { fail('An ArrayBuffer is detached and could not be transferred'); }
        }
        if (detached) for (let i = 0; i < detached.length; i += 2) {
            if (!host(detached[i], 17)) fail('The object is detached and could not be transferred');
        }
        // Transferred VideoFrames are closed: their copies hold the resource.
        if (closing) for (let i = 0; i < closing.length; ++i) host(closing[i], 21);
        // A getter can close a listed frame during serialization.
        if (audio) for (let i = 0; i < audio.length; i += 2) host(audio[i], 13);
        for (let i = 0; i < buffers.length; ++i) abTransfer(buffers[i]);
        for (let i = 0; i < moved.length; i += 2) {
            host(moved[i], 2, moved[i + 1]);
            if (ports) put(ports, ports.length, moved[i + 1]);
        }
        if (piped) for (let i = 0; i < piped.length; i += 2) {
            host(piped[i], 6, piped[i + 1]);
            if (streams) put(streams, streams.length, piped[i + 1][0]);
        }
        if (detached) for (let i = 0; i < detached.length; i += 2) {
            host(detached[i], 9);
            if (resources) put(resources, resources.length, detached[i + 1]);
        }
        if (audio) for (let i = 0; i < audio.length; i += 2) {
            host(audio[i], 14);
            if (resources) put(resources, resources.length, audio[i + 1]);
        }
        return result;
    }
    // [name, message] of a DOMException of this realm, else undefined: the accessors throw for anything else.
    function domParts(source) {
        try { return [domName(source), domMessage(source)]; } catch (_) { return undefined; }
    }
    clone.domParts = domParts;
    // [message, quota, requested] of a QuotaExceededError of this realm, else undefined.
    function qeeParts(source) {
        if (!QEEC) return undefined;
        try { return [domMessage(source), qeeQuota(source), qeeRequested(source)]; } catch (_) { return undefined; }
    }
    clone.qeeParts = qeeParts;
    function structuredClone(value, options = undefined) {
        if (!arguments.length) throw new TE('structuredClone requires a value');
        // Called on another realm's window (`otherWindow.structuredClone.call(window, v)`), the value is
        // deserialized into the receiver's relevant realm: that realm's own clone makes it (mode 25).
        if (this !== null && typeof this === 'object') {
            const other = host(this, 25, value, options);
            if (other !== undefined) return other[0];
        }
        return clone(value, options, undefined);
    }
    // The recorded WebAssembly modules, for the wire format of the realm (structured_clone.rs `wire_functions`).
    if (wasmModules !== undefined) define(clone, 'wasmModules', {value: wasmModules});
    return [structuredClone, clone];
})
