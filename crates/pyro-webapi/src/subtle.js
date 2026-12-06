// Web Crypto for one realm, made on its first SubtleCrypto call other than
// digest() or its first read of `CryptoKey`: the WebIDL conversions, algorithm
// normalization and the per-algorithm steps of the Web Crypto API, over the
// byte primitives of crypto_subtle.rs (`N`). Operations run synchronously and
// settle the promise they return, so error order follows the spec's steps.
//
// A CryptoKey keeps its internal slots in a private field: type, extractable,
// the key algorithm (`alg`, plain data), usages and the key material, which is
// native (crypto_subtle.rs KeyHandle: secret bytes; PKCS #8 or SPKI DER for EC
// and RSA keys; the 32 raw bytes for Ed25519 and X25519; the 64-byte seed of an
// ML-KEM private key, the encapsulation key of a public one). This script only
// passes the wrappers back to the natives. `cloneKey` shares them for
// structured clone (they are immutable).
((N, I) => {
  'use strict';
  // Everything this module takes from the language comes from `I`, the realm's intrinsics captured before page script
  // ran (install.js `intrinsics`): the module is made on the page's first use of Web Crypto, after the page replaced
  // whatever it liked. The bytes of a key are never values of this script either: they stay in native key material
  // (`N`, crypto_subtle.rs KeyHandle), which this script can only hand back to the natives. No page-replaceable
  // function is called on a method lookup (`.slice(`, `.push(`), and no list is iterated, spread or destructured
  // when it could hold key material (those read `Array.prototype[Symbol.iterator]`): native results are read by index.
  const {
    apply, TypeError: TypeErrorC, domException: dom, Uint8Array: Uint8ArrayC, ArrayBuffer: ArrayBufferC, defineProperty,
    getOwnPropertyDescriptor: ownDescriptor, getOwnPropertyNames, keys: objectKeys, freeze, isView, append,
    promiseResolve, promiseReject, abLength, abSlice, viewBuffer, viewOffset, viewLength, typedTag, dvBuffer, dvOffset,
    dvLength, u8Slice, jsonStringify: stringify, strCharCodeAt, strSlice, fromCharCode, mathTrunc,
    symbolIterator: iteratorKey, symbolToStringTag,
  } = I;
  // The constructor's token: only this script holds it.
  const token = freeze({ __proto__: null });

  const isObject = (v) => (typeof v === 'object' && v !== null) || typeof v === 'function';
  const notSupported = (message) => dom('NotSupportedError', message);
  const syntax = (message) => dom('SyntaxError', message);
  const data = (message) => dom('DataError', message);
  const access = (message) => dom('InvalidAccessError', message);
  const operation = (message) => dom('OperationError', message);
  const run = (f) => {
    try {
      return promiseResolve(f());
    } catch (e) {
      return promiseReject(e);
    }
  };
  const len = (typed) => apply(viewLength, typed, []);
  const copyList = (list) => {
    const out = [];
    for (let i = 0; i < list.length; i++) append(out, list[i]);
    return out;
  };
  const cat = (...lists) => {
    const out = [];
    for (let i = 0; i < lists.length; i++) for (let j = 0; j < lists[i].length; j++) append(out, lists[i][j]);
    return out;
  };
  const pick = (list, allowed) => {
    const out = [];
    for (let i = 0; i < list.length; i++) if (has(allowed, list[i])) append(out, list[i]);
    return out;
  };
  const isUint8Array = (v) => isObject(v) && isView(v) && apply(typedTag, v, []) === 'Uint8Array';
  const tail = (name) => apply(strSlice, name, [4]);
  const has = (list, value) => {
    for (let i = 0; i < list.length; i++) if (list[i] === value) return true;
    return false;
  };
  const asciiUpper = (s) => {
    let out = '';
    for (let i = 0; i < s.length; i++) {
      const c = apply(strCharCodeAt, s, [i]);
      out += fromCharCode(c >= 97 && c <= 122 ? c - 32 : c);
    }
    return out;
  };
  const view = (buffer) => new Uint8ArrayC(buffer);

  // ----- WebIDL conversions ------------------------------------------------

  const required = (args, count, method) => {
    if (args.length < count) {
      throw new TypeErrorC(`Failed to execute '${method}' on 'SubtleCrypto': ${count} arguments required, but only ${args.length} present.`);
    }
  };
  // A BufferSource, unconverted: [buffer, offset, length] or undefined. Not
  // [AllowShared]: a SharedArrayBuffer or a view of one is not one.
  const bufferSource = (v) => {
    if (!isObject(v)) return undefined;
    if (isView(v)) {
      const b = apply(typedTag, v, []) !== undefined
        ? [apply(viewBuffer, v, []), apply(viewOffset, v, []), apply(viewLength, v, [])]
        : [apply(dvBuffer, v, []), apply(dvOffset, v, []), apply(dvLength, v, [])];
      try {
        apply(abLength, b[0], []);
      } catch (_) {
        return undefined;
      }
      return b;
    }
    try {
      return [v, 0, apply(abLength, v, [])];
    } catch (_) {
      return undefined;
    }
  };
  const requireBuffer = (v, what) => {
    const b = bufferSource(v);
    if (b === undefined) throw new TypeErrorC(`${what} is not of type '(ArrayBuffer or ArrayBufferView)'`);
    return b;
  };
  // "Get a copy of the bytes held by the buffer source".
  const copy = (b) => {
    let length = 0;
    try {
      length = apply(abLength, b[0], []);
    } catch (_) {
      return new Uint8ArrayC(0);
    }
    // (A view over a buffer detached before it was read, as digest() sees after crypto.rs ran the
    // algorithm's name getter, is zero bytes long: slicing a detached buffer would throw.)
    if (b[1] + b[2] > length || b[2] === 0) return new Uint8ArrayC(0);
    return view(apply(abSlice, b[0], [b[1], b[1] + b[2]]));
  };
  const bytesOf = (v, what) => copy(requireBuffer(v, what));
  // Key data is `{ buffer }` (a BufferSource the page gave, converted), `{ jwk }`, or `{ key }`: key material a native
  // made (the output of a derivation or an unwrapping), which has never been a value of this script.
  // As a native takes it:
  const keyInput = (keyData) => (keyData.key !== undefined ? keyData.key : copy(keyData.buffer));
  // As key material:
  const secretInput = (keyData) =>
    keyData.key !== undefined ? keyData.key : N.keyFromUint8Array(copy(keyData.buffer));
  const toBoolean = (v) => !!v;
  const toString = (v) => `${v}`;
  const enforceRange = (v, max, what) => {
    let n = +v;
    if (n !== n || n === Infinity || n === -Infinity) throw new TypeErrorC(`${what} is not a finite number`);
    n = mathTrunc(n);
    if (n < 0 || n > max) throw new TypeErrorC(`${what} is outside the accepted range`);
    return n + 0;
  };
  const FORMATS = ['raw', 'raw-secret', 'raw-public', 'raw-private', 'raw-seed', 'spki', 'pkcs8', 'jwk'];
  const USAGES = ['encrypt', 'decrypt', 'sign', 'verify', 'deriveKey', 'deriveBits', 'wrapKey', 'unwrapKey'];
  // These are valid KeyUsage enum values even when the selected algorithm
  // cannot use them. Its own usage checks run after WebIDL conversion.
  const KEM_USAGES = ['encapsulateKey', 'encapsulateBits', 'decapsulateKey', 'decapsulateBits'];
  const ALL_USAGES = cat(USAGES, KEM_USAGES);
  const keyFormat = (v) => {
    const format = toString(v);
    if (!has(FORMATS, format)) throw new TypeErrorC(`The provided value '${format}' is not a valid enum value of type KeyFormat.`);
    return format;
  };
  const keyUsages = (v) => {
    if (!isObject(v) || typeof v[iteratorKey] !== 'function') throw new TypeErrorC('The provided value cannot be converted to a sequence.');
    const out = [];
    for (const item of v) {
      const usage = toString(item);
      if (!has(USAGES, usage) && !has(KEM_USAGES, usage)) {
        throw new TypeErrorC(`The provided value '${usage}' is not a valid enum value of type KeyUsage.`);
      }
      append(out, usage);
    }
    return out;
  };
  // `priv` and `pub` are the AKP members of RFC 9964 (the Modern Algorithms partial JsonWebKey).
  const JWK_MEMBERS = ['alg', 'crv', 'd', 'dp', 'dq', 'e', 'ext', 'k', 'key_ops', 'kty', 'n', 'oth', 'p', 'priv', 'pub', 'q', 'qi', 'use', 'x', 'y'];
  const jsonWebKey = (v) => {
    const jwk = { __proto__: null };
    if (v === undefined || v === null) return jwk;
    if (!isObject(v)) throw new TypeErrorC('The provided value is not of type JsonWebKey');
    for (let i = 0; i < JWK_MEMBERS.length; i++) {
      const member = JWK_MEMBERS[i];
      const value = v[member];
      if (value === undefined) continue;
      if (member === 'ext') jwk.ext = toBoolean(value);
      else if (member === 'key_ops') jwk.key_ops = sequenceOfStrings(value);
      else if (member === 'oth') jwk.oth = value;
      else jwk[member] = toString(value);
    }
    return jwk;
  };
  const sequenceOfStrings = (v) => {
    if (!isObject(v) || typeof v[iteratorKey] !== 'function') throw new TypeErrorC('The provided value cannot be converted to a sequence.');
    const out = [];
    for (const item of v) append(out, toString(item));
    return out;
  };
  // (BufferSource or JsonWebKey)
  const keyDataUnion = (v) => {
    const b = bufferSource(v);
    if (b !== undefined) return { buffer: b };
    if (v !== undefined && v !== null && !isObject(v)) throw new TypeErrorC("The provided value is not of type '(ArrayBuffer or ArrayBufferView or JsonWebKey)'");
    return { jwk: jsonWebKey(v) };
  };

  // ----- Algorithm normalization -----------------------------------------

  const CHACHA = 'ChaCha20-Poly1305';
  const AES = ['AES-CTR', 'AES-CBC', 'AES-GCM', 'AES-KW', 'AES-OCB'];
  const RSA = ['RSASSA-PKCS1-v1_5', 'RSA-PSS', 'RSA-OAEP'];
  // Key encapsulation mechanisms: ML-KEM (FIPS 203) and the concrete hybrid KEMs, plus ML-DSA (FIPS 204).
  // Their keys are "AKP" JWKs and import/export raw-public and raw-seed; ML-KEM and ML-DSA also have spki and pkcs8.
  const MLDSA = ['ML-DSA-44', 'ML-DSA-65', 'ML-DSA-87'];
  const isMlDsa = (name) => has(MLDSA, name);
  const MLKEM = ['ML-KEM-512', 'ML-KEM-768', 'ML-KEM-1024'];
  const KEMS = cat(MLKEM, ['MLKEM768-P256', 'MLKEM768-X25519', 'MLKEM1024-P384']);
  const isKem = (name) => has(KEMS, name);
  const isAkp = (name) => isKem(name) || isMlDsa(name);
  const ASYMMETRIC = cat(RSA, ['ECDSA', 'ECDH', 'Ed25519', 'Ed448', 'X25519', 'X448'], MLDSA, KEMS);
  const SHA = ['SHA-1', 'SHA-256', 'SHA-384', 'SHA-512'];
    const ARGON2 = ['Argon2d', 'Argon2i', 'Argon2id'];
  const isArgon2 = (name) => has(ARGON2, name);
  const KMAC = ['KMAC128', 'KMAC256'];
  const isKmac = (name) => name === 'KMAC128' || name === 'KMAC256';
  // Algorithms whose secret keys use "raw-secret" (not "raw") as their raw format.
  const rawSecretOnly = (name) => name === CHACHA || name === 'AES-OCB' || isKmac(name) || isArgon2(name);
  // The Keccak digests of the Modern Algorithms spec; their parameters are dictionaries.
  const XOF = { 'SHA3-256': '', 'SHA3-384': '', 'SHA3-512': '', cSHAKE128: 'CShakeParams', cSHAKE256: 'CShakeParams',
    TurboSHAKE128: 'TurboShakeParams', TurboSHAKE256: 'TurboShakeParams', KT128: 'KangarooTwelveParams', KT256: 'KangarooTwelveParams' };
  const map = (names, type) => {
    const out = {};
    for (let i = 0; i < names.length; i++) out[names[i]] = type;
    return out;
  };
  const cipher = { [CHACHA]: 'AeadParams', 'RSA-OAEP': 'RsaOaepParams', 'AES-CTR': 'AesCtrParams', 'AES-CBC': 'AesCbcParams', 'AES-GCM': 'AesGcmParams', 'AES-OCB': 'AeadParams' };
  const signer = { 'RSASSA-PKCS1-v1_5': '', 'RSA-PSS': 'RsaPssParams', ECDSA: 'EcdsaParams', Ed25519: '', Ed448: 'Ed448Params', ...map(MLDSA, 'ContextParams'), HMAC: '', ...map(KMAC, 'KmacParams') };
  const REGISTRY = {
    encrypt: cipher,
    decrypt: cipher,
    sign: signer,
    verify: signer,
    digest: { ...map(SHA, ''), ...XOF },
    generateKey: {
      ...map(RSA, 'RsaHashedKeyGenParams'), ECDSA: 'EcKeyGenParams', ECDH: 'EcKeyGenParams', Ed25519: '', Ed448: '', X25519: '', X448: '', ...map(MLDSA, ''), ...map(KEMS, ''),
      [CHACHA]: '', ...map(AES, 'AesKeyGenParams'), HMAC: 'HmacKeyGenParams', ...map(KMAC, 'KmacKeyGenParams'),
    },
    deriveBits: { ECDH: 'EcdhKeyDeriveParams', X25519: 'EcdhKeyDeriveParams', X448: 'EcdhKeyDeriveParams', HKDF: 'HkdfParams', PBKDF2: 'Pbkdf2Params', ...map(ARGON2, 'Argon2Params') },
    importKey: {
      ...map(RSA, 'RsaHashedImportParams'), ECDSA: 'EcKeyImportParams', ECDH: 'EcKeyImportParams', Ed25519: '', Ed448: '', X25519: '', X448: '', ...map(MLDSA, ''), ...map(KEMS, ''),
      [CHACHA]: '', ...map(AES, ''), HMAC: 'HmacImportParams', HKDF: '', PBKDF2: '', ...map(KMAC, 'KmacImportParams'), ...map(ARGON2, ''),
    },
    exportKey: map(cat(ASYMMETRIC, AES, [CHACHA, 'HMAC'], KMAC), ''),
    wrapKey: { 'AES-KW': '' },
    unwrapKey: { 'AES-KW': '' },
    encapsulate: map(KEMS, ''),
    decapsulate: map(KEMS, ''),
    'get key length': { [CHACHA]: '', ...map(AES, 'AesDerivedKeyParams'), HMAC: 'HmacImportParams', HKDF: '', PBKDF2: '', ...map(ARGON2, '') },
  };
  const BS = 1, BS_OPT = 2, HASH = 3, ULONG = 4, ULONG_OPT = 5, USHORT = 6, OCTET = 7, OCTET_OPT = 8, STRING = 9, BIGINT = 10, KEY = 11;
  // Members of each dictionary, inherited ones first, then in lexicographic order.
  const DICTIONARIES = {
    AeadParams: [['additionalData', BS_OPT], ['iv', BS], ['tagLength', OCTET_OPT]],
    AesCbcParams: [['iv', BS]],
    AesCtrParams: [['counter', BS], ['length', OCTET]],
    AesGcmParams: [['additionalData', BS_OPT], ['iv', BS], ['tagLength', OCTET_OPT]],
    AesKeyGenParams: [['length', USHORT]],
    AesDerivedKeyParams: [['length', USHORT]],
    HmacImportParams: [['hash', HASH], ['length', ULONG_OPT]],
    HmacKeyGenParams: [['hash', HASH], ['length', ULONG_OPT]],
    RsaHashedKeyGenParams: [['modulusLength', ULONG], ['publicExponent', BIGINT], ['hash', HASH]],
    RsaHashedImportParams: [['hash', HASH]],
    RsaPssParams: [['saltLength', ULONG]],
    RsaOaepParams: [['label', BS_OPT]],
    EcKeyGenParams: [['namedCurve', STRING]],
    EcKeyImportParams: [['namedCurve', STRING]],
    EcdsaParams: [['hash', HASH]],
    EcdhKeyDeriveParams: [['public', KEY]],
    HkdfParams: [['hash', HASH], ['info', BS], ['salt', BS]],
    Pbkdf2Params: [['hash', HASH], ['iterations', ULONG], ['salt', BS]],
    CShakeParams: [['customization', BS_OPT], ['functionName', BS_OPT], ['outputLength', ULONG]],
    TurboShakeParams: [['domainSeparation', OCTET_OPT], ['outputLength', ULONG]],
    KangarooTwelveParams: [['customization', BS_OPT], ['outputLength', ULONG]],
    KmacKeyGenParams: [['length', ULONG_OPT]],
    KmacImportParams: [['length', ULONG_OPT]],
    KmacParams: [['customization', BS_OPT], ['outputLength', ULONG]],
    Argon2Params: [
      ['associatedData', BS_OPT], ['memory', ULONG], ['nonce', BS], ['parallelism', ULONG],
      ['passes', ULONG], ['secretValue', BS_OPT], ['version', OCTET_OPT],
    ],
    ContextParams: [['context', BS_OPT]],
    Ed448Params: [['context', BS_OPT]],
  };
  const algorithmName = (alg) => {
    if (!isObject(alg)) throw new TypeErrorC('Algorithm: the provided value is not an object');
    const name = alg.name;
    if (name === undefined) throw new TypeErrorC("Algorithm: required member 'name' is missing");
    return toString(name);
  };
  const HASHES = map(SHA, '');
  function normalize(alg, op, registered = REGISTRY[op]) {
    if (!isObject(alg)) return normalize({ name: toString(alg) }, op, registered);
    const name = algorithmName(alg);
    const upper = asciiUpper(name);
    let found;
    // Own keys only: page code may add enumerable members to Object.prototype.
    const names = objectKeys(registered);
    for (let i = 0; i < names.length; i++) {
      if (asciiUpper(names[i]) === upper) found = names[i];
    }
    if (found === undefined) throw notSupported(`Algorithm '${name}' is not supported for ${op}`);
    const type = registered[found];
    const out = { name: found };
    if (type === '') return out;
    algorithmName(alg);
    // HashAlgorithmIdentifier members are converted with the dictionary and
    // normalized after it (WebCrypto "normalize an algorithm"), so a missing
    // required member is a TypeError before an unknown hash is NotSupported.
    let hashes;
    const dictionary = DICTIONARIES[type];
    for (let d = 0; d < dictionary.length; d++) {
      const member = dictionary[d][0], kind = dictionary[d][1];
      const value = alg[member];
      if (value === undefined) {
        if (kind === BS_OPT || kind === ULONG_OPT || kind === OCTET_OPT) continue;
        throw new TypeErrorC(`${type}: required member '${member}' is missing`);
      }
      const what = `${type}.${member}`;
      switch (kind) {
        case BS: case BS_OPT: out[member] = bytesOf(value, what); break;
        case HASH:
          out[member] = isObject(value) ? value : toString(value);
          append(hashes || (hashes = []), member);
          break;
        case ULONG: case ULONG_OPT: out[member] = enforceRange(value, 0xffffffff, what); break;
        case USHORT: out[member] = enforceRange(value, 0xffff, what); break;
        case OCTET: case OCTET_OPT: out[member] = enforceRange(value, 0xff, what); break;
        case STRING: out[member] = toString(value); break;
        case BIGINT:
          if (!isView(value) || apply(typedTag, value, []) !== 'Uint8Array') throw new TypeErrorC(`${what} is not of type 'Uint8Array'`);
          out[member] = apply(u8Slice, value, []);
          break;
        case KEY: {
          const key = localKey(value);
          if (key === undefined) throw new TypeErrorC(`${what} is not of type 'CryptoKey'`);
          out[member] = key;
          break;
        }
      }
    }
    // Keccak digests are registered for digest() only: HMAC, HKDF, PBKDF2 and RSA run over SHA-1 and SHA-2.
    if (hashes) for (let i = 0; i < hashes.length; i++) out[hashes[i]] = normalize(out[hashes[i]], 'digest', HASHES);
    return out;
  }
  // wrapKey/unwrapKey: the algorithm's own operation, else encrypt/decrypt.
  const normalizeWrap = (alg, op, fallback) => {
    try {
      return normalize(alg, op);
    } catch (_) {
      return normalize(alg, fallback);
    }
  };

  // ----- CryptoKey ---------------------------------------------------------

  let slotsOf;
  class CryptoKey {
    #k;
    // A rest parameter keeps the interface object's length at 0.
    constructor(...a) {
      if (a[0] !== token) throw new TypeErrorC('Illegal constructor');
      this.#k = a[1];
    }
    get type() {
      return this.#k.type;
    }
    get extractable() {
      return this.#k.extractable;
    }
    get algorithm() {
      return this.#k.algorithm;
    }
    get usages() {
      return this.#k.usagesObject;
    }
    static {
      slotsOf = (v) => (isObject(v) && #k in v ? v.#k : undefined);
    }
  }
  const keyProperties = getOwnPropertyNames(CryptoKey.prototype);
  for (let n = 0; n < keyProperties.length; n++) {
    const key = keyProperties[n];
    if (key === 'constructor') continue;
    const desc = ownDescriptor(CryptoKey.prototype, key);
    desc.enumerable = true;
    defineProperty(CryptoKey.prototype, key, desc);
  }
  defineProperty(CryptoKey.prototype, symbolToStringTag, { value: 'CryptoKey', configurable: true });

  // The `algorithm` attribute's object, made once per key.
  const algorithmObject = (alg) => {
    const out = { name: alg.name };
    if (alg.length !== undefined) out.length = alg.length;
    if (alg.namedCurve !== undefined) out.namedCurve = alg.namedCurve;
    if (alg.modulusLength !== undefined) {
      out.modulusLength = alg.modulusLength;
      out.publicExponent = apply(u8Slice, alg.publicExponent, []);
    }
    if (alg.hash !== undefined) out.hash = { name: alg.hash };
    return out;
  };
  const canonicalUsages = (usages) => {
    const out = [];
    for (let i = 0; i < ALL_USAGES.length; i++) if (has(usages, ALL_USAGES[i])) append(out, ALL_USAGES[i]);
    return out;
  };
  const makeKey = (type, extractable, alg, usages, material) => {
    const ordered = canonicalUsages(usages);
    return new CryptoKey(token, {
      type, extractable, alg, usages: ordered, material,
      algorithm: algorithmObject(alg), usagesObject: copyList(ordered),
    });
  };
  const localKey = value => {
    if (slotsOf(value) !== undefined) return value;
    return isObject(value) ? N.foreignKey(value) : undefined;
  };
  const keyArg = (v, what) => {
    const k = slotsOf(localKey(v));
    if (k === undefined) throw new TypeErrorC(`${what} is not of type 'CryptoKey'`);
    return k;
  };
  const checkKey = (k, normalized, usage) => {
    if (normalized.name !== k.alg.name) throw access(`The key is not a ${normalized.name} key`);
    if (!has(k.usages, usage)) throw access(`The key does not allow '${usage}'`);
  };
  const checkUsages = (usages, allowed) => {
    for (let i = 0; i < usages.length; i++) if (!has(allowed, usages[i])) throw syntax(`Cannot create a key with usage '${usages[i]}'`);
  };

  // ----- Per-algorithm steps ---------------------------------------------

  const asymKind = (name) => {
    if (name === 'ECDSA' || name === 'ECDH') return 'EC';
    if (name === 'Ed25519' || name === 'Ed448' || name === 'X25519' || name === 'X448') return name;
    if (isMlDsa(name)) return 'ML-DSA';
    if (isKem(name)) return 'KEM';
    return 'RSA';
  };
  // The `curve` argument of the natives: the named curve of an EC key, the full name of a KEM or ML-DSA key.
  const asymParam = (name, namedCurve) => namedCurve || (isAkp(name) ? name : '');
  const SIGN_KEY = { public: ['verify'], private: ['sign'] };
  const CRYPT_KEY = { public: ['encrypt', 'wrapKey'], private: ['decrypt', 'unwrapKey'] };
  const DERIVE_KEY = { public: [], private: ['deriveKey', 'deriveBits'] };
  const KEM_KEY = { public: ['encapsulateKey', 'encapsulateBits'], private: ['decapsulateKey', 'decapsulateBits'] };
  const pairUsages = (name) => {
    if (isKem(name)) return KEM_KEY;
    if (name === 'RSA-OAEP') return CRYPT_KEY;
    if (name === 'ECDH' || name === 'X25519' || name === 'X448') return DERIVE_KEY;
    return SIGN_KEY;
  };
  const SECRET_USAGES = {
    [CHACHA]: ['encrypt', 'decrypt', 'wrapKey', 'unwrapKey'],
    'AES-CTR': ['encrypt', 'decrypt', 'wrapKey', 'unwrapKey'],
    'AES-CBC': ['encrypt', 'decrypt', 'wrapKey', 'unwrapKey'],
    'AES-GCM': ['encrypt', 'decrypt', 'wrapKey', 'unwrapKey'],
    'AES-OCB': ['encrypt', 'decrypt', 'wrapKey', 'unwrapKey'],
    'AES-KW': ['wrapKey', 'unwrapKey'],
    HMAC: ['sign', 'verify'],
    KMAC128: ['sign', 'verify'],
    KMAC256: ['sign', 'verify'],
    HKDF: ['deriveKey', 'deriveBits'],
    PBKDF2: ['deriveKey', 'deriveBits'],
    Argon2d: ['deriveKey', 'deriveBits'],
    Argon2i: ['deriveKey', 'deriveBits'],
    Argon2id: ['deriveKey', 'deriveBits'],
  };
  const CURVES = ['P-256', 'P-384', 'P-521'];
  const hmacBlockBits = (hash) => (hash === 'SHA-384' || hash === 'SHA-512' ? 1024 : 512);
  const JWK_HASH = { 'SHA-1': '1', 'SHA-256': '256', 'SHA-384': '384', 'SHA-512': '512' };
  const rsaJwkAlg = (name, hash) => {
    if (name === 'RSA-OAEP') return hash === 'SHA-1' ? 'RSA-OAEP' : `RSA-OAEP-${JWK_HASH[hash]}`;
    return (name === 'RSA-PSS' ? 'PS' : 'RS') + JWK_HASH[hash];
  };
  const ES_ALG = { 'P-256': 'ES256', 'P-384': 'ES384', 'P-521': 'ES512' };

  // The checks every JWK import makes after its key-type specific ones.
  const jwkCommon = (jwk, usages, extractable, use) => {
    if (usages.length > 0 && jwk.use !== undefined && jwk.use !== use) throw data(`The JWK 'use' member must be '${use}'`);
    if (jwk.key_ops !== undefined) {
      const ops = jwk.key_ops;
      for (let i = 0; i < ops.length; i++) {
        for (let j = 0; j < i; j++) if (ops[j] === ops[i]) throw data("The JWK 'key_ops' member has duplicates");
      }
      for (let i = 0; i < usages.length; i++) if (!has(ops, usages[i])) throw data(`The JWK 'key_ops' member does not allow '${usages[i]}'`);
    }
    if (jwk.ext === false && extractable) throw data("The JWK 'ext' member is false but the key is extractable");
  };
  function importSecret(format, keyData, normalized, extractable, usages) {
    const name = normalized.name;
    if ((name === 'HKDF' || name === 'PBKDF2') && format !== 'raw') throw notSupported(`${name} keys can only be imported as 'raw'`);
    if (isArgon2(name) && format !== 'raw-secret') throw notSupported(`${name} keys can only be imported as 'raw-secret'`);
    checkUsages(usages, SECRET_USAGES[name]);
    if (name === 'HKDF' || name === 'PBKDF2' || isArgon2(name)) {
      if (extractable) throw syntax(`${name} keys cannot be extractable`);
      return makeKey('secret', false, { name }, usages, secretInput(keyData));
    }
    let bytes;
    if (format === (rawSecretOnly(name) ? 'raw-secret' : 'raw')) {
      bytes = secretInput(keyData);
    } else if (format === 'jwk') {
      const jwk = keyData.jwk;
      if (jwk.kty !== 'oct') throw data("The JWK 'kty' member must be 'oct'");
      if (jwk.k === undefined) throw data("The JWK 'k' member is missing");
      bytes = N.keyFromBase64(jwk.k);
      if (name === CHACHA) {
        if (N.keyLength(bytes) !== 32) throw data('ChaCha20-Poly1305 keys must be 256 bits');
        if (jwk.alg !== undefined && jwk.alg !== 'C20P') throw data("The JWK 'alg' member must be 'C20P'");
      } else if (name === 'HMAC') {
        if (jwk.alg !== undefined && jwk.alg !== `HS${JWK_HASH[normalized.hash.name]}`) throw data("The JWK 'alg' member does not match the hash");
      } else if (isKmac(name)) {
        if (jwk.alg !== undefined && jwk.alg !== `K${tail(name)}`) throw data("The JWK 'alg' member does not match the algorithm");
      } else {
        const bits = N.keyLength(bytes) * 8;
        if (bits !== 128 && bits !== 192 && bits !== 256) throw data('AES key data must be 128, 192 or 256 bits');
        if (jwk.alg !== undefined && jwk.alg !== `A${bits}${tail(name)}`) throw data("The JWK 'alg' member does not match the key");
      }
      jwkCommon(jwk, usages, extractable, name === 'HMAC' || isKmac(name) ? 'sig' : 'enc');
    } else {
      throw notSupported(`${name} keys cannot be imported as '${format}'`);
    }
    const bits = N.keyLength(bytes) * 8;
    if (name === CHACHA) {
      if (bits !== 256) throw data('ChaCha20-Poly1305 keys must be 256 bits');
      return makeKey('secret', extractable, {name}, usages, bytes);
    }
    if (name === 'HMAC') {
      if (bits === 0) throw data('HMAC key data must not be empty');
      let length = bits;
      if (normalized.length !== undefined) {
        if (normalized.length > bits || normalized.length <= bits - 8) throw data('The HMAC length does not match the key data');
        length = normalized.length;
      }
      return makeKey('secret', extractable, { name, length, hash: normalized.hash.name }, usages, bytes);
    }
    if (isKmac(name)) {
      // As for HMAC: the key is the data, and a length member may only trim the last byte's unused bits.
      if (bits === 0) throw data('KMAC key data must not be empty');
      let length = bits;
      if (normalized.length !== undefined) {
        if (normalized.length > bits || normalized.length <= bits - 8) throw data('The KMAC length does not match the key data');
        length = normalized.length;
      }
      return makeKey('secret', extractable, { name, length }, usages, bytes);
    }
    if (bits !== 128 && bits !== 192 && bits !== 256) throw data('AES key data must be 128, 192 or 256 bits');
    return makeKey('secret', extractable, { name, length: bits }, usages, bytes);
  }

  // The JWK members importAsym takes, in its order, after the key-type checks.
  function asymJwk(jwk, normalized, extractable, usages) {
    const name = normalized.name;
    const kind = asymKind(name);
    const allowed = pairUsages(name);
    checkUsages(usages, (isAkp(name) ? jwk.priv : jwk.d) !== undefined ? allowed.private : allowed.public);
    if (isAkp(name)) {
      // Modern Algorithms: an AKP key whose `alg` names the parameter set.
      if (jwk.kty !== 'AKP') throw data("The JWK 'kty' member must be 'AKP'");
      if (jwk.alg !== name) throw data(`The JWK 'alg' member must be '${name}'`);
      jwkCommon(jwk, usages, extractable, isMlDsa(name) ? 'sig' : 'enc');
      return [jwk.pub, jwk.priv];
    }
    if (kind === 'EC') {
      if (jwk.kty !== 'EC') throw data("The JWK 'kty' member must be 'EC'");
      if (jwk.crv !== normalized.namedCurve) throw data("The JWK 'crv' member does not match the namedCurve");
      if (name === 'ECDSA' && jwk.alg !== undefined && jwk.alg !== ES_ALG[normalized.namedCurve]) throw data("The JWK 'alg' member does not match the curve");
      jwkCommon(jwk, usages, extractable, name === 'ECDSA' ? 'sig' : 'enc');
      return [jwk.d, jwk.x, jwk.y];
    }
    if (kind === 'RSA') {
      if (jwk.kty !== 'RSA') throw data("The JWK 'kty' member must be 'RSA'");
      if (jwk.alg !== undefined && jwk.alg !== rsaJwkAlg(name, normalized.hash.name)) throw data("The JWK 'alg' member does not match the hash");
      jwkCommon(jwk, usages, extractable, name === 'RSA-OAEP' ? 'enc' : 'sig');
      if (jwk.oth !== undefined) throw notSupported('RSA keys with more than two primes are not supported');
      return [jwk.n, jwk.e, jwk.d, jwk.p, jwk.q, jwk.dp, jwk.dq, jwk.qi];
    }
    if (jwk.kty !== 'OKP') throw data("The JWK 'kty' member must be 'OKP'");
    if (jwk.crv !== name) throw data(`The JWK 'crv' member must be '${name}'`);
    if ((name === 'Ed25519' || name === 'Ed448') && jwk.alg !== undefined && jwk.alg !== name && jwk.alg !== 'EdDSA') throw data(`The JWK 'alg' member must be '${name}' or 'EdDSA'`);
    jwkCommon(jwk, usages, extractable, (name === 'Ed25519' || name === 'Ed448') ? 'sig' : 'enc');
    return [jwk.d, jwk.x];
  }

  function importAsym(format, keyData, normalized, extractable, usages) {
    const name = normalized.name;
    const kind = asymKind(name);
    const allowed = pairUsages(name);
    if (kind === 'EC' && !has(CURVES, normalized.namedCurve)) throw notSupported(`Unsupported namedCurve '${normalized.namedCurve}'`);
    let input;
    if (format === 'jwk') {
      input = asymJwk(keyData.jwk, normalized, extractable, usages);
    } else {
      if (format !== 'raw' && format !== 'pkcs8' && format !== 'spki') throw notSupported(`${name} keys cannot be imported as '${format}'`);
      if (format === 'raw' && kind === 'RSA') throw notSupported('RSA keys cannot be imported as raw');
      checkUsages(usages, format === 'pkcs8' ? allowed.private : allowed.public);
      input = keyInput(keyData);
    }
    const result = N.importAsym(kind, normalized.namedCurve || '', format, input);
    const type = result[0];
    const alg = { name };
    if (kind === 'EC') alg.namedCurve = normalized.namedCurve;
    if (kind === 'RSA') {
      alg.modulusLength = result[2];
      alg.publicExponent = result[3];
      alg.hash = normalized.hash.name;
    }
    return makeKey(type, extractable, alg, usages, result[1]);
  }

  // A CryptoKey's algorithm name, and the byte length of an AKP (ML-KEM, hybrid KEM, ML-DSA) key's material.
  const KNOWN_KEYS = cat(ASYMMETRIC, AES, [CHACHA, 'HMAC', 'HKDF', 'PBKDF2'], KMAC, ARGON2);
  const AKP_MATERIAL = {
    'ML-DSA-44': { private: [32], public: [1312] }, 'ML-DSA-65': { private: [32], public: [1952] },
    'ML-DSA-87': { private: [32], public: [2592] },
    'ML-KEM-512': { private: [64], public: [800] }, 'ML-KEM-768': { private: [64], public: [1184] },
    'ML-KEM-1024': { private: [64], public: [1568] }, 'MLKEM768-P256': { private: [32], public: [1249] },
    'MLKEM768-X25519': { private: [32], public: [1216] }, 'MLKEM1024-P384': { private: [32], public: [1665] },
  };
  const AKP_FORMATS = ['raw-public', 'raw-seed', 'jwk'];
  const akpFormats = (name) => (has(MLKEM, name) || isMlDsa(name) ? cat(['spki', 'pkcs8'], AKP_FORMATS) : AKP_FORMATS);
  function importAkp(format, keyData, normalized, extractable, usages) {
    const name = normalized.name;
    const kind = asymKind(name);
    const allowed = pairUsages(name);
    let input;
    if (format === 'jwk') {
      input = asymJwk(keyData.jwk, normalized, extractable, usages);
    } else {
      if (!has(akpFormats(name), format)) throw notSupported(`${name} keys cannot be imported as '${format}'`);
      const priv = format === 'pkcs8' || format === 'raw-seed';
      checkUsages(usages, priv ? allowed.private : allowed.public);
      input = keyInput(keyData);
    }
    const result = N.importAsym(kind, name, format, input);
    return makeKey(result[0], extractable, { name }, usages, result[1]);
  }
  function exportAkp(format, k) {
    const name = k.alg.name;
    const kind = asymKind(name);
    if (!has(akpFormats(name), format)) throw notSupported(`${name} keys cannot be exported as '${format}'`);
    if ((format === 'spki' || format === 'raw-public') && k.type !== 'public') throw access(`Only public keys can be exported as '${format}'`);
    if ((format === 'pkcs8' || format === 'raw-seed') && k.type !== 'private') throw access(`Only private keys can be exported as '${format}'`);
    const out = N.exportAsym(kind, name, k.type, format, k.material);
    if (format !== 'jwk') return out;
    const jwk = { alg: name, ext: k.extractable, key_ops: copyList(k.usages), kty: 'AKP' };
    if (k.type === 'private') jwk.priv = out[1];
    jwk.pub = out[0];
    return jwk;
  }

  // Modern Web Crypto names raw formats by key type. Classic symmetric
  // and asymmetric algorithms retain raw as an alias for their existing format.
  function resolveKeyFormat(format, name) {
    if (isAkp(name)) return format;
    if (format === 'raw-secret' && !rawSecretOnly(name) && SECRET_USAGES[name]) return 'raw';
    if (format === 'raw-public' && !SECRET_USAGES[name]) return 'raw';
    return format;
  }
  function importKeyStep(format, keyData, normalized, extractable, usages) {
    const name = normalized.name;
    if (format === 'jwk' ? keyData.jwk === undefined : keyData.buffer === undefined && keyData.key === undefined) {
      throw new TypeErrorC(format === 'jwk' ? 'Key data must be a JsonWebKey for the jwk format' : 'Key data must be a BufferSource for this format');
    }
    format = resolveKeyFormat(format, name);
    const key = SECRET_USAGES[name] ? importSecret(format, keyData, normalized, extractable, usages)
      : isAkp(name) ? importAkp(format, keyData, normalized, extractable, usages) : importAsym(format, keyData, normalized, extractable, usages);
    const k = slotsOf(key);
    if ((k.type === 'secret' || k.type === 'private') && k.usages.length === 0) throw syntax('Usages cannot be empty when creating a key.');
    return key;
  }

  function exportKeyStep(format, k) {
    const name = k.alg.name;
    if (name === 'HKDF' || name === 'PBKDF2' || isArgon2(name)) throw notSupported(`${name} keys cannot be exported`);
    if (!k.extractable) throw access('The key is not extractable');
    format = resolveKeyFormat(format, name);
    if (k.type === 'secret') {
      if (format === (rawSecretOnly(name) ? 'raw-secret' : 'raw')) return N.reveal(k.material);
      if (format !== 'jwk') throw notSupported(`${name} keys cannot be exported as '${format}'`);
      let alg;
      if (name === CHACHA) alg = 'C20P';
      else if (name === 'HMAC') alg = `HS${JWK_HASH[k.alg.hash]}`;
      else if (isKmac(name)) alg = `K${tail(name)}`;
      else alg = `A${N.keyLength(k.material) * 8}${tail(name)}`;
      return { alg, ext: k.extractable, k: N.revealBase64(k.material), key_ops: copyList(k.usages), kty: 'oct' };
    }
    if (isAkp(name)) return exportAkp(format, k);
    const kind = asymKind(name);
    if (format !== 'raw' && format !== 'pkcs8' && format !== 'spki' && format !== 'jwk') throw notSupported(`${name} keys cannot be exported as '${format}'`);
    if (format === 'raw' && kind === 'RSA') throw notSupported('RSA keys cannot be exported as raw');
    if ((format === 'spki' || format === 'raw') && k.type !== 'public') throw access(`Only public keys can be exported as '${format}'`);
    if (format === 'pkcs8' && k.type !== 'private') throw access("Only private keys can be exported as 'pkcs8'");
    const out = N.exportAsym(kind, k.alg.namedCurve || '', k.type, format, k.material);
    if (format !== 'jwk') return out;
    const ops = copyList(k.usages);
    if (kind === 'EC') {
      const jwk = { crv: k.alg.namedCurve };
      if (k.type === 'private') jwk.d = out[0];
      return assign(jwk, { ext: k.extractable, key_ops: ops, kty: 'EC', x: out[k.type === 'private' ? 1 : 0], y: out[k.type === 'private' ? 2 : 1] });
    }
    if (kind === 'RSA') {
      const jwk = { alg: rsaJwkAlg(name, k.alg.hash) };
      if (k.type === 'private') {
        return assign(jwk, { d: out[2], dp: out[5], dq: out[6], e: out[1], ext: k.extractable, key_ops: ops, kty: 'RSA', n: out[0], p: out[3], q: out[4], qi: out[7] });
      }
      return assign(jwk, { e: out[1], ext: k.extractable, key_ops: ops, kty: 'RSA', n: out[0] });
    }
    const jwk = (name === 'Ed25519' || name === 'Ed448') ? { alg: name, crv: name } : { crv: name };
    if (k.type === 'private') jwk.d = out[0];
    return assign(jwk, { ext: k.extractable, key_ops: ops, kty: 'OKP', x: out[k.type === 'private' ? 1 : 0] });
  }
  const assign = (target, source) => {
    const names = objectKeys(source);
    for (let i = 0; i < names.length; i++) target[names[i]] = source[names[i]];
    return target;
  };

  function generateKeyStep(normalized, extractable, usages) {
    const name = normalized.name;
    if (SECRET_USAGES[name]) {
      checkUsages(usages, SECRET_USAGES[name]);
      let alg, bytes;
      if (name === CHACHA) {
        alg = {name};
        bytes = N.randomKey(32);
      } else if (name === 'HMAC') {
        let length = normalized.length;
        if (length === undefined) length = hmacBlockBits(normalized.hash.name);
        else if (length === 0) throw operation('The HMAC key length must not be zero');
        alg = { name, length, hash: normalized.hash.name };
        bytes = N.randomKey(mathTrunc((length + 7) / 8));
      } else if (isKmac(name)) {
        let length = normalized.length;
        if (length === undefined) length = name === 'KMAC128' ? 128 : 256;
        else if (length === 0) throw operation('The KMAC key length must not be zero');
        alg = { name, length };
        bytes = N.randomKey(mathTrunc((length + 7) / 8));
      } else {
        const length = normalized.length;
        if (length !== 128 && length !== 192 && length !== 256) throw operation('AES key length must be 128, 192 or 256 bits');
        alg = { name, length };
        bytes = N.randomKey(length >> 3);
      }
      if (usages.length === 0) throw syntax('Usages cannot be empty when creating a key.');
      return makeKey('secret', extractable, alg, usages, bytes);
    }
    const kind = asymKind(name);
    const allowed = pairUsages(name);
    checkUsages(usages, cat(allowed.public, allowed.private));
    const alg = { name };
    if (kind === 'EC') {
      if (!has(CURVES, normalized.namedCurve)) throw notSupported(`Unsupported namedCurve '${normalized.namedCurve}'`);
      alg.namedCurve = normalized.namedCurve;
    }
    if (kind === 'RSA') {
      alg.modulusLength = normalized.modulusLength;
      alg.publicExponent = normalized.publicExponent;
      alg.hash = normalized.hash.name;
    }
    const pair = N.generateAsym(kind, asymParam(name, alg.namedCurve), normalized.modulusLength || 0, normalized.publicExponent);
    const privateUsages = pick(usages, allowed.private);
    if (privateUsages.length === 0) throw syntax('Usages cannot be empty when creating a key.');
    return {
      privateKey: makeKey('private', extractable, alg, privateUsages, pair[0]),
      publicKey: makeKey('public', true, alg, pick(usages, allowed.public), pair[1]),
    };
  }

  const NONE = new Uint8ArrayC(0);
  const TAG_LENGTHS = [32, 64, 96, 104, 112, 120, 128];
  const OCB_TAG_LENGTHS = [64, 96, 128];
  function validateCipher(n) {
    switch (n.name) {
      case CHACHA:
        if (n.iv.length !== 12) throw operation('ChaCha20-Poly1305 requires a 96-bit IV');
        if (n.tagLength !== undefined && n.tagLength !== 128) throw operation('ChaCha20-Poly1305 requires a 128-bit tag');
        break;
      case 'AES-CBC':
        if (n.iv.length !== 16) throw operation('The AES-CBC iv must be 16 bytes');
        break;
      case 'AES-CTR':
        if (n.counter.length !== 16) throw operation('The AES-CTR counter must be 16 bytes');
        if (n.length === 0 || n.length > 128) throw operation('The AES-CTR length must be between 1 and 128');
        break;
      case 'AES-OCB':
        if (n.iv.length < 1 || n.iv.length > 15) throw operation('The AES-OCB iv must be 1 to 15 bytes');
        if (n.tagLength !== undefined && !has(OCB_TAG_LENGTHS, n.tagLength)) throw operation(`${n.tagLength} is not a valid AES-OCB tag length`);
        break;
      case 'AES-GCM':
        if (!n.iv.length) throw operation('The AES-GCM iv must not be empty');
        if (n.tagLength !== undefined && !has(TAG_LENGTHS, n.tagLength)) throw operation(`${n.tagLength} is not a valid AES-GCM tag length`);
        break;
    }
  }
  // `keep`: the result becomes a key (unwrapKey): it is native key material, never an ArrayBuffer.
  function cryptStep(encrypt, normalized, k, bytes, keep) {
    const name = normalized.name;
    validateCipher(normalized);
    switch (name) {
      case CHACHA:
        return N.chacha20Poly1305(encrypt, k.material, normalized.iv, bytes, normalized.additionalData || NONE, keep);
      case 'AES-CBC':
        return N.aesCbc(encrypt, k.material, normalized.iv, bytes, keep);
      case 'AES-CTR':
        return N.aesCtr(k.material, normalized.counter, normalized.length, bytes, keep);
      case 'AES-GCM': {
        const tagLength = normalized.tagLength === undefined ? 128 : normalized.tagLength;
        return N.aesGcm(encrypt, k.material, normalized.iv, bytes, normalized.additionalData || NONE, tagLength >> 3, keep);
      }
      case 'AES-OCB':
        return N.aesOcb(encrypt, k.material, normalized.iv, bytes, normalized.additionalData || NONE, (normalized.tagLength === undefined ? 128 : normalized.tagLength) >> 3, keep);
      case 'RSA-OAEP':
        if (k.type !== (encrypt ? 'public' : 'private')) throw access(`RSA-OAEP ${encrypt ? 'encryption' : 'decryption'} needs a ${encrypt ? 'public' : 'private'} key`);
        return N.rsaOaep(encrypt, k.alg.hash, normalized.label || NONE, k.material, bytes, keep);
    }
    throw notSupported(`${name} cannot ${encrypt ? 'encrypt' : 'decrypt'}`);
  }

  // SHA-3, cSHAKE, TurboSHAKE, KangarooTwelve and KMAC over keccak.rs. `first` and `second` are the
  // algorithm's two byte-string parameters (KMAC: the key and the customization string, KT: the
  // customization); lengths are in bits and must be whole bytes. With `signature`: KMAC verification.
  function keccak(name, bytes, outputLength, first, second, domain, signature) {
    if (outputLength !== undefined && outputLength % 8 !== 0) throw operation('The outputLength must be a whole number of bytes');
    return N.keccak(name, bytes, outputLength === undefined ? 0 : outputLength / 8, first || NONE, second || NONE, domain || 0, signature);
  }
  function digestStep(n, bytes) {
    switch (n.name) {
      case 'cSHAKE128': case 'cSHAKE256':
        return keccak(n.name, bytes, n.outputLength, n.functionName, n.customization);
      case 'TurboSHAKE128': case 'TurboSHAKE256': {
        const domain = n.domainSeparation === undefined ? 0x1f : n.domainSeparation;
        if (domain < 0x01 || domain > 0x7f) throw operation('The domainSeparation must be between 0x01 and 0x7f');
        return keccak(n.name, bytes, n.outputLength, undefined, undefined, domain);
      }
      case 'KT128': case 'KT256':
        return keccak(n.name, bytes, n.outputLength, n.customization);
      default:
        return keccak(n.name, bytes);
    }
  }

  const signKind = (name) => (name === 'RSASSA-PKCS1-v1_5' ? 'PKCS1' : name === 'RSA-PSS' ? 'PSS' : asymKind(name));
  function signStep(normalized, k, bytes) {
    const name = normalized.name;
    if (name === 'HMAC') return N.hmac(k.alg.hash, k.material, bytes);
    if (isKmac(name)) return keccak(name, bytes, normalized.outputLength, k.material, normalized.customization);
    if (k.type !== 'private') throw access('Signing needs a private key');
    const hash = name === 'ECDSA' ? normalized.hash.name : k.alg.hash;
    return N.signAsym(signKind(name), asymParam(name, k.alg.namedCurve), hash, normalized.saltLength || 0, k.material, bytes, normalized.context);
  }
  function verifyStep(normalized, k, signature, bytes) {
    const name = normalized.name;
    if (name === 'HMAC') return N.hmac(k.alg.hash, k.material, bytes, signature);
    if (isKmac(name)) return keccak(name, bytes, normalized.outputLength, k.material, normalized.customization, 0, signature);
    if (k.type !== 'public') throw access('Verifying needs a public key');
    const hash = name === 'ECDSA' ? normalized.hash.name : k.alg.hash;
    return N.verifyAsym(signKind(name), asymParam(name, k.alg.namedCurve), hash, normalized.saltLength || 0, k.material, signature, bytes, normalized.context);
  }

  const digestBytes = {'SHA-1': 20, 'SHA-256': 32, 'SHA-384': 48, 'SHA-512': 64};
  function validateKdf(n, length) {
    if (isArgon2(n.name)) {
      if (length === null || length % 8 !== 0 || length < 32) throw operation('The Argon2 length must be a multiple of 8 and at least 32 bits');
      if (n.passes === 0) throw operation('The Argon2 passes must not be zero');
      if (n.parallelism === 0 || n.parallelism > 0xffffff) throw operation('The Argon2 parallelism is out of range');
      if (n.memory < 8 * n.parallelism) throw operation('The Argon2 memory must be at least 8 * parallelism');
      if (n.version !== undefined && n.version !== 0x13) throw operation('Unsupported Argon2 version');
      return;
    }
    if (length === null || length % 8 !== 0) throw operation('The length must be a multiple of 8');
    if (n.name === 'HKDF' && length / 8 > 255 * digestBytes[n.hash.name]) throw operation('The HKDF length is too large for the hash');
    if (n.name === 'PBKDF2' && n.iterations === 0) throw operation('The PBKDF2 iterations must not be zero');
  }
  // The bits of a derivation: an ArrayBuffer, or with `keep` (deriveKey) native key material.
  function deriveBitsStep(normalized, k, length, keep) {
    const name = normalized.name;
    if (name === 'HKDF' || name === 'PBKDF2' || isArgon2(name)) {
      validateKdf(normalized, length);
      if (name === 'HKDF') return N.hkdf(normalized.hash.name, k.material, normalized.salt, normalized.info, length / 8, keep);
      if (name === 'PBKDF2') return N.pbkdf2(normalized.hash.name, k.material, normalized.salt, normalized.iterations, length / 8, keep);
      return N.argon2(name, k.material, normalized.nonce, normalized.parallelism, normalized.memory, normalized.passes,
        normalized.version === undefined ? 0x13 : normalized.version, normalized.secretValue || NONE, normalized.associatedData || NONE, length / 8, keep);
    }
    const peer = slotsOf(normalized.public);
    if (peer.type !== 'public') throw access('The public member must be a public key');
    if (peer.alg.name !== k.alg.name) throw access('The public key is not of the same algorithm');
    if (peer.alg.namedCurve !== k.alg.namedCurve) throw access('The public key is not on the same curve');
    if (k.type !== 'private') throw access('The base key must be a private key');
    const shared = N.deriveAsym(asymKind(name), k.alg.namedCurve || '', k.material, peer.material);
    return keep ? N.truncate(shared, length) : N.reveal(shared, length);
  }
  function keyLength(normalized) {
    const name = normalized.name;
    if (name === CHACHA) return 256;
    if (name === 'HKDF' || name === 'PBKDF2' || isArgon2(name)) return null;
    if (name === 'HMAC') {
      if (normalized.length === undefined) return hmacBlockBits(normalized.hash.name);
      if (normalized.length === 0) throw new TypeErrorC('The HMAC length must not be zero');
      return normalized.length;
    }
    if (normalized.length !== 128 && normalized.length !== 192 && normalized.length !== 256) throw operation('AES key length must be 128, 192 or 256 bits');
    return normalized.length;
  }
  const optionalLength = (v) => (v === undefined || v === null ? null : enforceRange(v, 0xffffffff, 'length'));

  // Decide support without generating a key, encrypting bytes or guessing
  // an unavailable key or data argument. Normalization reads the same Web IDL
  // dictionaries as the actual operation.
  function checkSupport(op, algorithm, length) {
    if (op === 'encapsulateKey' || op === 'encapsulateBits') op = 'encapsulate';
    if (op === 'decapsulateKey' || op === 'decapsulateBits') op = 'decapsulate';
    if (op === 'getPublicKey') return has(ASYMMETRIC, normalize(algorithm, 'exportKey').name);
    if (!ownDescriptor(REGISTRY, op)) return false;
    let n;
    try {
      n = normalize(algorithm, op);
    } catch (e) {
      if (op === 'wrapKey') return checkSupport('encrypt', algorithm, length);
      if (op === 'unwrapKey') return checkSupport('decrypt', algorithm, length);
      return false;
    }
    const name = n.name;
    if (op === 'digest' || op === 'sign' || op === 'verify') {
      // The parameter checks digestStep, KMAC and ML-DSA make before computing anything.
      if (n.outputLength !== undefined && n.outputLength % 8 !== 0) return false;
      if (n.domainSeparation !== undefined && (n.domainSeparation < 0x01 || n.domainSeparation > 0x7f)) return false;
      if (n.context !== undefined && n.context.length > 255) return false;
    }
    if (op === 'encrypt' || op === 'decrypt') validateCipher(n);
    if (op === 'get key length') { keyLength(n); return true; }
    if (op === 'generateKey') {
      if (has(RSA, name)) return N.supportsRsaGeneration(n.modulusLength, n.publicExponent);
      if (has(AES, name) || name === 'HMAC' || name === CHACHA) { keyLength(n); return true; }
    }
    if (op === 'generateKey' || op === 'importKey') {
      if (name === 'ECDH' || name === 'ECDSA') return has(CURVES, n.namedCurve);
      if ((name === 'HMAC' || isKmac(name)) && n.length === 0) return false;
    }
    if (op === 'deriveBits') {
      if (name === 'HKDF' || name === 'PBKDF2' || isArgon2(name)) validateKdf(n, length);
      else {
        const peer = slotsOf(n.public);
        if (peer.type !== 'public' || peer.alg.name !== name) return false;
        const bits = name === 'X25519' ? 256 : name === 'X448' ? 448 : {'P-256': 256, 'P-384': 384, 'P-521': 528}[peer.alg.namedCurve];
        return length === null || length <= bits;
      }
    }
    return true;
  }
  const SUPPORT_OPS = ['encrypt', 'decrypt', 'sign', 'verify', 'digest', 'generateKey', 'deriveKey', 'deriveBits', 'importKey',
    'exportKey', 'wrapKey', 'unwrapKey', 'encapsulateKey', 'encapsulateBits', 'decapsulateKey', 'decapsulateBits', 'getPublicKey'];
  function sharedKeySupported(algorithm) {
    const normalized = normalize(algorithm, 'importKey');
    const usages = SECRET_USAGES[normalized.name];
    if (!usages) return false;
    try {
      importKeyStep('raw-secret', { buffer: [new ArrayBufferC(32), 0, 32] }, normalized, false, [usages[0]]);
      return true;
    } catch (_) {
      return false;
    }
  }
  const asAlgorithm = value => isObject(value) ? value : toString(value);
  function supports(operationName, algorithmValue, lengthOrAlgorithm) {
    const op = toString(operationName), algorithm = asAlgorithm(algorithmValue);
    const hasAlgorithm = lengthOrAlgorithm != null && typeof lengthOrAlgorithm !== 'number';
    const other = hasAlgorithm ? asAlgorithm(lengthOrAlgorithm) : null;
    let length = hasAlgorithm ? null : optionalLength(lengthOrAlgorithm);
    // Only the public operation names (the registry also keys the internal "encapsulate" and "decapsulate").
    if (!has(SUPPORT_OPS, op)) return false;
    try {
      if (op === 'deriveKey' && hasAlgorithm) {
        if (!checkSupport('importKey', other, null) || !checkSupport('get key length', other, null)) return false;
        length = keyLength(normalize(other, 'get key length'));
        return checkSupport('deriveBits', algorithm, length);
      }
      if (hasAlgorithm && op === 'unwrapKey' && !checkSupport('importKey', other, null)) return false;
      if (hasAlgorithm && op === 'wrapKey' && !checkSupport('exportKey', other, null)) return false;
      // The shared key is a 256-bit "raw-secret" import: the algorithm must accept 32 bytes that way.
      if (hasAlgorithm && (op === 'encapsulateKey' || op === 'decapsulateKey') && !sharedKeySupported(other)) return false;
      // "get key length" is an internal operation, never a public operation name.
      return op !== 'get key length' && checkSupport(op, algorithm, length);
    } catch (_) {
      return false;
    }
  }

  // ----- SubtleCrypto methods ----------------------------------------------

  const methods = {
    getPublicKey(args) {
      required(args, 2, 'getPublicKey');
      const k = keyArg(args[0], 'parameter 1'), usages = keyUsages(args[1]);
      const name = k.alg.name;
      if (!has(ASYMMETRIC, name)) throw notSupported(`${name} does not support deriving a public key`);
      if (k.type !== 'private') return N.rejectOnTask(access('A private key is required'));
      try { checkUsages(usages, pairUsages(name).public); }
      catch (error) { return N.rejectOnTask(error); }
      const algorithm = k.alg;
      return N.publicOf(asymKind(name), asymParam(name, algorithm.namedCurve), k.material, material =>
        makeKey('public', true, algorithm, usages, material));
    },
    // Key encapsulation (Modern Algorithms 3.2.1-3.2.4). The shared key is imported as "raw-secret" with the caller's
    // algorithm, so its usages, extractability and any HMAC length are checked as by importKey.
    encapsulateKey(args) {
      required(args, 5, 'encapsulateKey');
      const k = keyArg(args[1], 'parameter 2');
      const extractable = toBoolean(args[3]);
      const usages = keyUsages(args[4]);
      const normalized = normalize(args[0], 'encapsulate');
      const sharedAlgorithm = normalize(args[2], 'importKey');
      checkKey(k, normalized, 'encapsulateKey');
      if (k.type !== 'public') throw access('Encapsulation needs a public key');
      const encapsulated = N.kemEncapsulate(k.alg.name, k.material);
      const sharedKey = importKeyStep('raw-secret', { key: encapsulated[1] }, sharedAlgorithm, extractable, usages);
      return { ciphertext: encapsulated[0], sharedKey };
    },
    encapsulateBits(args) {
      required(args, 2, 'encapsulateBits');
      const k = keyArg(args[1], 'parameter 2');
      const normalized = normalize(args[0], 'encapsulate');
      checkKey(k, normalized, 'encapsulateBits');
      if (k.type !== 'public') throw access('Encapsulation needs a public key');
      const encapsulated = N.kemEncapsulate(k.alg.name, k.material);
      return { ciphertext: encapsulated[0], sharedKey: N.reveal(encapsulated[1]) };
    },
    decapsulateKey(args) {
      required(args, 6, 'decapsulateKey');
      const k = keyArg(args[1], 'parameter 2');
      const source = requireBuffer(args[2], 'parameter 3');
      const extractable = toBoolean(args[4]);
      const usages = keyUsages(args[5]);
      const normalized = normalize(args[0], 'decapsulate');
      const sharedAlgorithm = normalize(args[3], 'importKey');
      const ciphertext = copy(source);
      checkKey(k, normalized, 'decapsulateKey');
      if (k.type !== 'private') throw access('Decapsulation needs a private key');
      const shared = N.kemDecapsulate(k.alg.name, k.material, ciphertext, true);
      return importKeyStep('raw-secret', { key: shared }, sharedAlgorithm, extractable, usages);
    },
    decapsulateBits(args) {
      required(args, 3, 'decapsulateBits');
      const k = keyArg(args[1], 'parameter 2');
      const source = requireBuffer(args[2], 'parameter 3');
      const normalized = normalize(args[0], 'decapsulate');
      const ciphertext = copy(source);
      checkKey(k, normalized, 'decapsulateBits');
      if (k.type !== 'private') throw access('Decapsulation needs a private key');
      return N.kemDecapsulate(k.alg.name, k.material, ciphertext);
    },
    // Reached for the digests crypto.rs does not run itself (SHA-3, cSHAKE, TurboSHAKE, KangarooTwelve) and
    // for names that are none of them, which normalize() rejects.
    digest(args) {
      required(args, 2, 'digest');
      const source = requireBuffer(args[1], 'parameter 2');
      const normalized = normalize(args[0], 'digest');
      return digestStep(normalized, copy(source));
    },
    encrypt(args) {
      required(args, 3, 'encrypt');
      const algorithm = args[0], keyValue = args[1], dataValue = args[2];
      const k = keyArg(keyValue, 'parameter 2');
      const source = requireBuffer(dataValue, 'parameter 3');
      const normalized = normalize(algorithm, 'encrypt');
      const bytes = copy(source);
      checkKey(k, normalized, 'encrypt');
      return cryptStep(true, normalized, k, bytes);
    },
    decrypt(args) {
      required(args, 3, 'decrypt');
      const algorithm = args[0], keyValue = args[1], dataValue = args[2];
      const k = keyArg(keyValue, 'parameter 2');
      const source = requireBuffer(dataValue, 'parameter 3');
      const normalized = normalize(algorithm, 'decrypt');
      const bytes = copy(source);
      checkKey(k, normalized, 'decrypt');
      return cryptStep(false, normalized, k, bytes);
    },
    sign(args) {
      required(args, 3, 'sign');
      const algorithm = args[0], keyValue = args[1], dataValue = args[2];
      const k = keyArg(keyValue, 'parameter 2');
      const source = requireBuffer(dataValue, 'parameter 3');
      const normalized = normalize(algorithm, 'sign');
      const bytes = copy(source);
      checkKey(k, normalized, 'sign');
      return signStep(normalized, k, bytes);
    },
    verify(args) {
      required(args, 4, 'verify');
      const algorithm = args[0], keyValue = args[1], signatureValue = args[2], dataValue = args[3];
      const k = keyArg(keyValue, 'parameter 2');
      const signatureSource = requireBuffer(signatureValue, 'parameter 3');
      const source = requireBuffer(dataValue, 'parameter 4');
      const normalized = normalize(algorithm, 'verify');
      const signature = copy(signatureSource);
      const bytes = copy(source);
      checkKey(k, normalized, 'verify');
      return verifyStep(normalized, k, signature, bytes);
    },
    generateKey(args) {
      required(args, 3, 'generateKey');
      const algorithm = args[0], extractableValue = args[1], usagesValue = args[2];
      const extractable = toBoolean(extractableValue);
      const usages = keyUsages(usagesValue);
      return generateKeyStep(normalize(algorithm, 'generateKey'), extractable, usages);
    },
    deriveKey(args) {
      required(args, 5, 'deriveKey');
      const algorithm = args[0], baseKey = args[1], derivedKeyType = args[2], extractableValue = args[3], usagesValue = args[4];
      const k = keyArg(baseKey, 'parameter 2');
      const extractable = toBoolean(extractableValue);
      const usages = keyUsages(usagesValue);
      const normalized = normalize(algorithm, 'deriveBits');
      const importAlgorithm = normalize(derivedKeyType, 'importKey');
      const lengthAlgorithm = normalize(derivedKeyType, 'get key length');
      checkKey(k, normalized, 'deriveKey');
      const length = keyLength(lengthAlgorithm);
      const secret = deriveBitsStep(normalized, k, length, true);
      return importKeyStep('raw-secret', { key: secret }, importAlgorithm, extractable, usages);
    },
    deriveBits(args) {
      required(args, 2, 'deriveBits');
      const algorithm = args[0], baseKey = args[1], lengthValue = args[2];
      const k = keyArg(baseKey, 'parameter 2');
      const length = optionalLength(lengthValue);
      const normalized = normalize(algorithm, 'deriveBits');
      checkKey(k, normalized, 'deriveBits');
      return deriveBitsStep(normalized, k, length);
    },
    importKey(args) {
      required(args, 5, 'importKey');
      const formatValue = args[0], keyDataValue = args[1], algorithm = args[2], extractableValue = args[3], usagesValue = args[4];
      const format = keyFormat(formatValue);
      const keyData = keyDataUnion(keyDataValue);
      const extractable = toBoolean(extractableValue);
      const usages = keyUsages(usagesValue);
      const normalized = normalize(algorithm, 'importKey');
      return importKeyStep(format, keyData, normalized, extractable, usages);
    },
    exportKey(args) {
      required(args, 2, 'exportKey');
      const format = keyFormat(args[0]);
      return exportKeyStep(format, keyArg(args[1], 'parameter 2'));
    },
    wrapKey(args) {
      required(args, 4, 'wrapKey');
      const formatValue = args[0], keyValue = args[1], wrappingKeyValue = args[2], algorithm = args[3];
      const format = keyFormat(formatValue);
      const k = keyArg(keyValue, 'parameter 2');
      const wrapping = keyArg(wrappingKeyValue, 'parameter 3');
      const normalized = normalizeWrap(algorithm, 'wrapKey', 'encrypt');
      checkKey(wrapping, normalized, 'wrapKey');
      const exported = exportKeyStep(format, k);
      const bytes = format === 'jwk' ? N.utf8Encode(stringify(exported)) : exported;
      if (normalized.name === 'AES-KW') return N.aesKw(true, wrapping.material, bytes);
      return cryptStep(true, normalized, wrapping, bytes);
    },
    unwrapKey(args) {
      required(args, 7, 'unwrapKey');
      const formatValue = args[0], wrappedValue = args[1], unwrappingKeyValue = args[2], algorithm = args[3];
      const keyAlgorithm = args[4], extractableValue = args[5], usagesValue = args[6];
      const format = keyFormat(formatValue);
      const wrappedSource = requireBuffer(wrappedValue, 'parameter 2');
      const unwrapping = keyArg(unwrappingKeyValue, 'parameter 3');
      const extractable = toBoolean(extractableValue);
      const usages = keyUsages(usagesValue);
      const normalized = normalizeWrap(algorithm, 'unwrapKey', 'decrypt');
      const importAlgorithm = normalize(keyAlgorithm, 'importKey');
      const wrapped = copy(wrappedSource);
      checkKey(unwrapping, normalized, 'unwrapKey');
      // The plaintext is key material (or a JSON Web Key holding it): it stays native, whether or not the new key is extractable.
      const bytes = normalized.name === 'AES-KW'
        ? N.aesKw(false, unwrapping.material, wrapped, true)
        : cryptStep(false, normalized, unwrapping, wrapped, true);
      const keyData = format === 'jwk' ? { jwk: N.parseJwk(bytes) } : { key: bytes };
      return importKeyStep(format, keyData, importAlgorithm, extractable, usages);
    },
  };

  return {
    CryptoKey,
    supports,
    // SubtleCrypto.<name>(...args) as a promise; argument errors reject it.
    call: (name, args) => run(() => methods[name](args)),
    // Structured clone: a copy of a CryptoKey of this realm, else undefined. Key material is immutable: the copy shares it.
    cloneKey(value) {
      const k = slotsOf(value);
      if (k === undefined) return undefined;
      const alg = { ...k.alg };
      if (alg.publicExponent !== undefined) alg.publicExponent = apply(u8Slice, alg.publicExponent, []);
      return makeKey(k.type, k.extractable, alg, k.usages, k.material);
    },
    // The cross-VM form of a CryptoKey of this realm: `[type, extractable, algorithm, usages, key material]`, the
    // material still native (the embedder moves its bytes with the message, never as a value of script).
    serializeKey(value) {
      const k = slotsOf(value);
      if (k === undefined) return undefined;
      // No prototype: the native reading it finds only what is set here.
      const alg = { __proto__: null, name: k.alg.name };
      const fields = ['length', 'namedCurve', 'modulusLength', 'hash'];
      for (let i = 0; i < fields.length; i++) {
        if (k.alg[fields[i]] !== undefined) alg[fields[i]] = k.alg[fields[i]];
      }
      if (k.alg.publicExponent !== undefined) alg.publicExponent = apply(u8Slice, k.alg.publicExponent, []);
      return [k.type, k.extractable, alg, copyList(k.usages), k.material];
    },
    // A CryptoKey of this realm from `serializeKey`'s parts (made by another realm's or VM's copy of this script, so
    // only their shape is checked); `given` is key material (crypto.rs `deserialize_key` made it from the bytes that arrived).
    deserializeKey(parts) {
      const bad = () => dom('DataCloneError', 'Malformed CryptoKey');
      if (!isObject(parts) || parts.length !== 5) throw bad();
      const type = parts[0], extractable = parts[1], source = parts[2], usages = parts[3], given = parts[4];
      if (type !== 'secret' && type !== 'public' && type !== 'private') throw bad();
      if (typeof extractable !== 'boolean' || !isObject(source)) throw bad();
      const named = ownDescriptor(source, 'name');
      if (!named || typeof named.value !== 'string') throw bad();
      if (!isObject(usages) || !N.isKey(given)) throw bad();
      const material = given;
      // The name must be an algorithm of this registry, and AKP key material must have its parameter set's length.
      if (!has(KNOWN_KEYS, named.value)) throw bad();
      if (isAkp(named.value) && !has(AKP_MATERIAL[named.value][type] || [], N.keyLength(material))) throw bad();
      const list = [];
      for (let i = 0; i < usages.length; i++) {
        if (!has(ALL_USAGES, usages[i])) throw bad();
        append(list, usages[i]);
      }
      // Own data properties only: nothing the receiving realm's prototypes add.
      const field = (key) => {
        const d = ownDescriptor(source, key);
        return d && 'value' in d ? d.value : undefined;
      };
      const alg = { name: named.value };
      if (typeof field('length') === 'number') alg.length = field('length');
      if (typeof field('namedCurve') === 'string') alg.namedCurve = field('namedCurve');
      if (typeof field('modulusLength') === 'number') alg.modulusLength = field('modulusLength');
      if (typeof field('hash') === 'string') alg.hash = field('hash');
      if (isUint8Array(field('publicExponent'))) alg.publicExponent = apply(u8Slice, field('publicExponent'), []);
      return makeKey(type, extractable, alg, list, material);
    },
  };
})
