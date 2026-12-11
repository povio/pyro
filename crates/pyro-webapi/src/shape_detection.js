// Shape Detection API (`FaceDetector`, `BarcodeDetector`, `TextDetector`) for Window and Worker realms
// (https://wicg.github.io/shape-detection-api/, https://wicg.github.io/shape-detection-api/text.html).
// Validates `ImageBitmapSource` inputs (via `native.inspectSource` / `ImageData` / `Blob`) and WebIDL options;
// without a platform detector backend, `detect()` resolves `[]` for valid clean sources and rejects `InvalidStateError`,
// `SecurityError`, or `NotSupportedError` as specified.
(function (native) {
  'use strict';
  const O = Object;
  const defineProperty = O.defineProperty;
  const PromiseC = Promise;
  const DOMExceptionC = DOMException;
  const TypeErrorC = TypeError;
  const BlobC = typeof Blob === 'function' ? Blob : null;
  const ImageDataC = typeof ImageData === 'function' ? ImageData : null;
  const SVGImageElementC = typeof SVGImageElement === 'function' ? SVGImageElement : null;
  const VideoFrameC = typeof VideoFrame === 'function' ? VideoFrame : null;
  const AbortSignalC = typeof AbortSignal === 'function' ? AbortSignal : null;
  const resolved = (v) => PromiseC.resolve(v);
  const rejected = (e) => PromiseC.reject(e);
  const isObj = (v) => v !== null && (typeof v === 'object' || typeof v === 'function');
  const tag = (C, name) => defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
  const enumerate = (C, length = 0) => {
    for (const target of [C.prototype, C]) {
      for (const k of O.getOwnPropertyNames(target)) {
        if (k === 'constructor' || k === 'prototype') continue;
        if (target === C && (k === 'length' || k === 'name')) continue;
        const d = O.getOwnPropertyDescriptor(target, k);
        d.enumerable = true;
        defineProperty(target, k, d);
      }
    }
    defineProperty(C, 'length', { value: length, configurable: true });
  };
  const illegalOp = (what, iface) => new TypeErrorC(`Failed to execute '${what}' on '${iface}': Illegal invocation`);

  const BARCODE_FORMATS = [
    'aztec', 'code_128', 'code_39', 'code_93', 'codabar', 'data_matrix',
    'ean_13', 'ean_8', 'itf', 'pdf417', 'qr_code', 'unknown', 'upc_a', 'upc_e',
  ];
  const SUPPORTED_BARCODE_FORMATS = BARCODE_FORMATS.filter((f) => f !== 'unknown');

  const inspectImage = (image, what) => {
    if (BlobC && image instanceof BlobC) {
      throw new DOMExceptionC(`${what}: Blob detection is not supported.`, 'NotSupportedError');
    }
    if (SVGImageElementC && image instanceof SVGImageElementC) {
      throw new DOMExceptionC(`${what}: SVGImageElement detection is not supported.`, 'NotSupportedError');
    }
    if (VideoFrameC && image instanceof VideoFrameC) {
      throw new DOMExceptionC(`${what}: VideoFrame detection is not supported.`, 'NotSupportedError');
    }
    if (ImageDataC && image instanceof ImageDataC) {
      if (image.data.buffer.byteLength === 0) {
        throw new DOMExceptionC(`${what}: The ImageData buffer has been detached.`, 'InvalidStateError');
      }
      return image.width > 0 && image.height > 0;
    }
    return native.inspectSource(image, what);
  };

  const faceSet = new WeakSet();
  class FaceDetector {
    constructor(options = {}) {
      if (options !== undefined && options !== null && !isObj(options)) {
        throw new TypeErrorC("Failed to construct 'FaceDetector': The provided value is not of type 'FaceDetectorOptions'.");
      }
      if (options != null && options.maxDetectedFaces !== undefined) {
        const n = Number(options.maxDetectedFaces);
        void ((Number.isFinite(n) ? (n >>> 0) : 0) & 0xffff);
      }
      if (options != null && options.fastMode !== undefined) {
        void !!options.fastMode;
      }
      faceSet.add(this);
    }
    detect(image) {
      if (!faceSet.has(this)) return rejected(illegalOp('detect', 'FaceDetector'));
      if (arguments.length < 1) {
        return rejected(new TypeErrorC("Failed to execute 'detect' on 'FaceDetector': 1 argument required, but only 0 present."));
      }
      try {
        inspectImage(image, "FaceDetector.detect");
        return resolved([]);
      } catch (e) {
        return rejected(e);
      }
    }
  }
  enumerate(FaceDetector, 0);
  tag(FaceDetector, 'FaceDetector');

  const barcodeSet = new WeakSet();
  class BarcodeDetector {
    constructor(options = {}) {
      if (options !== undefined && options !== null && !isObj(options)) {
        throw new TypeErrorC("Failed to construct 'BarcodeDetector': The provided value is not of type 'BarcodeDetectorOptions'.");
      }
      if (options != null && options.formats !== undefined) {
        const raw = options.formats;
        if (!isObj(raw) || typeof raw[Symbol.iterator] !== 'function') {
          throw new TypeErrorC("Failed to construct 'BarcodeDetector': Failed to read the 'formats' property from 'BarcodeDetectorOptions': The provided value cannot be converted to a sequence.");
        }
        const formats = [];
        for (const f of raw) {
          const s = String(f);
          if (!BARCODE_FORMATS.includes(s)) {
            throw new TypeErrorC(`Failed to construct 'BarcodeDetector': The provided value '${s}' is not a valid enum value of type BarcodeFormat.`);
          }
          formats.push(s);
        }
        if (formats.length === 0) {
          throw new TypeErrorC("Failed to construct 'BarcodeDetector': Hint 'formats' was provided, but was empty.");
        }
      }
      barcodeSet.add(this);
    }
    static getSupportedFormats() {
      return resolved(SUPPORTED_BARCODE_FORMATS.slice());
    }
    detect(image) {
      if (!barcodeSet.has(this)) return rejected(illegalOp('detect', 'BarcodeDetector'));
      if (arguments.length < 1) {
        return rejected(new TypeErrorC("Failed to execute 'detect' on 'BarcodeDetector': 1 argument required, but only 0 present."));
      }
      try {
        inspectImage(image, "BarcodeDetector.detect");
        return resolved([]);
      } catch (e) {
        return rejected(e);
      }
    }
  }
  enumerate(BarcodeDetector, 0);
  tag(BarcodeDetector, 'BarcodeDetector');

  const textSet = new WeakSet();
  class TextDetector {
    constructor() {
      textSet.add(this);
    }
    static availability(options) {
      if (arguments.length < 1) {
        return rejected(new TypeErrorC("Failed to execute 'availability' on 'TextDetector': 1 argument required, but only 0 present."));
      }
      if (options == null || !isObj(options)) {
        return rejected(new TypeErrorC("Failed to execute 'availability' on 'TextDetector': The provided value is not of type 'TextDetectorOptions'."));
      }
      if (options.languages === undefined || !isObj(options.languages) || typeof options.languages[Symbol.iterator] !== 'function') {
        return rejected(new TypeErrorC("Failed to execute 'availability' on 'TextDetector': Failed to read the 'languages' property from 'TextDetectorOptions': Required member is invalid."));
      }
      for (const lang of options.languages) void String(lang);
      return resolved('unavailable');
    }
    static create(options = {}) {
      if (options !== undefined && options !== null && !isObj(options)) {
        return rejected(new TypeErrorC("Failed to execute 'create' on 'TextDetector': The provided value is not of type 'TextDetectorCreateOptions'."));
      }
      if (options != null && options.signal !== undefined) {
        if (!AbortSignalC || !(options.signal instanceof AbortSignalC)) {
          return rejected(new TypeErrorC("Failed to execute 'create' on 'TextDetector': Failed to read the 'signal' property from 'TextDetectorCreateOptions': Failed to convert value to 'AbortSignal'."));
        }
        if (options.signal.aborted) {
          return rejected(options.signal.reason);
        }
      }
      if (options != null && options.languages !== undefined) {
        if (!isObj(options.languages) || typeof options.languages[Symbol.iterator] !== 'function') {
          return rejected(new TypeErrorC("Failed to execute 'create' on 'TextDetector': Failed to read the 'languages' property from 'TextDetectorCreateOptions': The provided value cannot be converted to a sequence."));
        }
        for (const lang of options.languages) void String(lang);
      }
      return resolved(new TextDetector());
    }
    detect(image) {
      if (!textSet.has(this)) return rejected(illegalOp('detect', 'TextDetector'));
      if (arguments.length < 1) {
        return rejected(new TypeErrorC("Failed to execute 'detect' on 'TextDetector': 1 argument required, but only 0 present."));
      }
      try {
        inspectImage(image, "TextDetector.detect");
        return resolved([]);
      } catch (e) {
        return rejected(e);
      }
    }
  }
  enumerate(TextDetector, 0);
  tag(TextDetector, 'TextDetector');

  return { FaceDetector, BarcodeDetector, TextDetector };
})
