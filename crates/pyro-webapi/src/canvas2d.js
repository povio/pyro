// Geometry Interfaces (DOMPointReadOnly, DOMPoint, DOMMatrixReadOnly,
// DOMMatrix) and the canvas 2D value types (Path2D, ImageData, CanvasGradient,
// CanvasPattern, TextMetrics) for one realm, made on first use (canvas.rs).
// Path2D records its commands; canvas.rs builds the geometry from them
// (`pathOps`) for isPointInPath/isPointInStroke, so one implementation of the
// path rules serves the context's current path and Path2D.
(function (natives) {
  'use strict';
  const secret = Symbol('pyro');
  const TypeErrorC = TypeError;
  const RangeErrorC = RangeError;
  const DOMExceptionC = DOMException;
  const NumberC = Number;
  const MathC = Math;
  const isFinite = NumberC.isFinite;
  const ArrayIsArray = Array.isArray;
  const Float32ArrayC = Float32Array;
  const Float64ArrayC = Float64Array;
  const Uint8ClampedArrayC = Uint8ClampedArray;
  const defineProperty = Object.defineProperty;
  const getOwnPropertyNames = Object.getOwnPropertyNames;
  const getOwnPropertyDescriptor = Object.getOwnPropertyDescriptor;
  const parseColor = natives.parseColor;
  const parseStopColor = natives.parseStopColor;
  const EventTargetC = globalThis.EventTarget;
  const addEventListenerF = EventTargetC.prototype.addEventListener;
  const ocListen = addEventListenerF;
  const ocUnlisten = EventTargetC.prototype.removeEventListener;
  const apply = Reflect.apply;

  function illegal() { return new TypeErrorC('Illegal constructor'); }
  function domError(name, message) { return new DOMExceptionC(message, name); }
  // Web IDL `double`: a TypeError for NaN and the infinities.
  function finite(value, what) {
    const n = +value;
    if (!isFinite(n)) throw new TypeErrorC(`${what} is non-finite.`);
    return n;
  }
  function unrestricted(value, fallback) { return value === undefined ? fallback : +value; }
  // Web IDL members are enumerable; a class's are not.
  function webidl(C, tag) {
    for (const proto of [C.prototype, C]) {
      for (const name of getOwnPropertyNames(proto)) {
        if (proto === C ? (name === 'prototype' || name === 'length' || name === 'name') : name === 'constructor') continue;
        const desc = getOwnPropertyDescriptor(proto, name);
        if (desc.get) defineProperty(desc.get, 'name', {value: `get ${name}`, configurable: true});
        if (desc.set) defineProperty(desc.set, 'name', {value: `set ${name}`, configurable: true});
        desc.enumerable = true;
        defineProperty(proto, name, desc);
      }
    }
    defineProperty(C.prototype, Symbol.toStringTag, { value: tag, configurable: true });
  }

  // ---- DOMPointReadOnly / DOMPoint -------------------------------------
  const pointState = new WeakMap();
  const mutableGeometry = new WeakSet();
  let rectParts, quadPoints, quadFromPoints;
  function pt(self) {
    const p = pointState.get(self);
    if (!p) throw new TypeErrorC('Illegal invocation');
    return p;
  }
  class DOMPointReadOnly {
    constructor(x = 0, y = 0, z = 0, w = 1) {
      pointState.set(this, { x: +x, y: +y, z: +z, w: +w });
    }
    static fromPoint(other = {}) { return pointFrom(DOMPointReadOnly, other); }
    get x() { return pt(this).x; }
    get y() { return pt(this).y; }
    get z() { return pt(this).z; }
    get w() { return pt(this).w; }
    matrixTransform(matrix = {}) {
      const m = matrixFromInit(matrix);
      const p = pt(this);
      return transformPoint(m, p.x, p.y, p.z, p.w);
    }
    toJSON() { const p = pt(this); return { x: p.x, y: p.y, z: p.z, w: p.w }; }
  }
  class DOMPoint extends DOMPointReadOnly {
    constructor(...args) { super(...args); mutableGeometry.add(this); }
    static fromPoint(other = {}) { return pointFrom(DOMPoint, other); }
    get x() { return pt(this).x; }
    set x(v) { pt(this).x = +v; }
    get y() { return pt(this).y; }
    set y(v) { pt(this).y = +v; }
    get z() { return pt(this).z; }
    set z(v) { pt(this).z = +v; }
    get w() { return pt(this).w; }
    set w(v) { pt(this).w = +v; }
  }
  function dict(value) {
    if (value === undefined || value === null) return {};
    if (typeof value !== 'object' && typeof value !== 'function') throw new TypeErrorC('The provided value is not an object.');
    return value;
  }
  function pointFrom(C, other) {
    const o = dict(other);
    return new C(unrestricted(o.x, 0), unrestricted(o.y, 0), unrestricted(o.z, 0), unrestricted(o.w, 1));
  }
  function rectFrom(C, other) {
    const source = dict(other);
    const height = unrestricted(source.height, 0), width = unrestricted(source.width, 0);
    return new C(unrestricted(source.x, 0), unrestricted(source.y, 0), width, height);
  }
  // DOMRectReadOnly and DOMRect are native Rust JsClasses (dom_rect.rs).
  const DOMRectReadOnly = globalThis.DOMRectReadOnly;
  const DOMRect = globalThis.DOMRect;
  const rectSetters = {
    x: Object.getOwnPropertyDescriptor(DOMRect.prototype, 'x').set,
    y: Object.getOwnPropertyDescriptor(DOMRect.prototype, 'y').set,
    width: Object.getOwnPropertyDescriptor(DOMRect.prototype, 'width').set,
    height: Object.getOwnPropertyDescriptor(DOMRect.prototype, 'height').set,
  };
  rectParts = o => o instanceof DOMRectReadOnly ? [o.x, o.y, o.width, o.height] : null;
  const isMutableRect = o => o instanceof DOMRect;
  const setRect = (rect, key, value) => { rectSetters[key].call(rect, value); };
  // ---- SVGRect values --------------------------------------------------
  // `SVGRect` is DOMRect's legacy window alias (the same interface object), but SVG's own rectangles (`createSVGRect()`, `getBBox()`, the
  // `viewBox` of an element) take Web IDL `float`s: a TypeError for NaN and the infinities. The
  // `viewBox` ones are live: `links` gives each its element's `read()` (the four numbers) and
  // `write(index, number)`, and `animVal` is read only.
  const svgRectLinks = new WeakMap();
  function svgRectSet(self, index, name, value) {
    const n = finite(value, `The provided float value for '${name}'`);
    const link = svgRectLinks.get(self);
    if (!link) { setRect(self, name, n); return; }
    if (link.animated) throw domError('NoModificationAllowedError', 'The object is read-only.');
    link.write(index, n);
  }
  function svgRectGet(self, index, inherited) {
    const link = svgRectLinks.get(self);
    return link ? link.read()[index] : inherited;
  }
  class SvgRectValue extends DOMRect {
    get x() { return svgRectGet(this, 0, super.x); }
    set x(value) { svgRectSet(this, 0, 'x', value); }
    get y() { return svgRectGet(this, 1, super.y); }
    set y(value) { svgRectSet(this, 1, 'y', value); }
    get width() { return svgRectGet(this, 2, super.width); }
    set width(value) { svgRectSet(this, 2, 'width', value); }
    get height() { return svgRectGet(this, 3, super.height); }
    set height(value) { svgRectSet(this, 3, 'height', value); }
  }
  function viewBoxRect(read, write, animated) {
    const rect = new SvgRectValue();
    svgRectLinks.set(rect, { read, write, animated });
    return rect;
  }
  class DOMQuad {
    #points;
    static {
      quadPoints = o => #points in o ? o.#points : null;
      quadFromPoints = points => {
        const quad = new DOMQuad(secret);
        quad.#points = points;
        return quad;
      };
    }
    constructor(p1 = {}, p2 = {}, p3 = {}, p4 = {}) {
      if (p1 === secret) return;
      this.#points = [pointFrom(DOMPoint, p1), pointFrom(DOMPoint, p2), pointFrom(DOMPoint, p3), pointFrom(DOMPoint, p4)];
    }
    static fromRect(other = {}) {
      const {x, y, width, height} = rectFrom(DOMRect, other);
      return new DOMQuad({x,y}, {x:x+width,y}, {x:x+width,y:y+height}, {x,y:y+height});
    }
    static fromQuad(other = {}) {
      const source = dict(other);
      return new DOMQuad(source.p1, source.p2, source.p3, source.p4);
    }
    get p1() { return this.#points[0]; } get p2() { return this.#points[1]; }
    get p3() { return this.#points[2]; } get p4() { return this.#points[3]; }
    getBounds() {
      const xs = this.#points.map(point => pt(point).x), ys = this.#points.map(point => pt(point).y);
      const x = MathC.min(...xs), y = MathC.min(...ys);
      return new DOMRect(x, y, MathC.max(...xs) - x, MathC.max(...ys) - y);
    }
    toJSON() {
      if (#points in this) {
        const [p1, p2, p3, p4] = this.#points;
        return { p1, p2, p3, p4 };
      }
      const tag = this && typeof this === 'object' ? this[Symbol.toStringTag] : undefined;
      if (tag !== 'DOMQuad') throw new TypeErrorC('Illegal invocation');
      return { p1: this.p1, p2: this.p2, p3: this.p3, p4: this.p4 };
    }
  }
  class DOMRectList {
    #rects;
    constructor(...args) {
      if (args[0] !== secret) throw illegal();
      this.#rects = args[1];
      this.#rects.forEach((value, index) => defineProperty(this, index, {value, enumerable: true, configurable: true}));
    }
    get length() { return this.#rects.length; }
    item(index) {
      if (!arguments.length) throw new TypeErrorC('An index is required');
      return this.#rects[index >>> 0] ?? null;
    }
  }
  defineProperty(DOMRectList.prototype, Symbol.iterator, {value: Array.prototype.values, writable: true, configurable: true});
  function transformPoint(m, x, y, z, w) {
    return new DOMPoint(
      m[0] * x + m[4] * y + m[8] * z + m[12] * w,
      m[1] * x + m[5] * y + m[9] * z + m[13] * w,
      m[2] * x + m[6] * y + m[10] * z + m[14] * w,
      m[3] * x + m[7] * y + m[11] * z + m[15] * w,
    );
  }

  // ---- DOMMatrixReadOnly / DOMMatrix -----------------------------------
  // Each matrix keeps m11..m44 in that order (`m[(i - 1) * 4 + (j - 1)]` is
  // mij): a = m11, b = m12, c = m21, d = m22, e = m41, f = m42.
  const matrixState = new WeakMap();
  function st(self) {
    const s = matrixState.get(self);
    if (!s) throw new TypeErrorC('Illegal invocation');
    return s;
  }
  const IDENTITY = [1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1];
  function make(C, m, is2D) {
    const o = Object.create(C.prototype);
    matrixState.set(o, { m: m.slice(), is2D });
    if (C === DOMMatrix) mutableGeometry.add(o);
    return o;
  }
  // C = A · B: the transform that applies B, then A.
  function multiply(a, b) {
    const c = new Array(16);
    for (let i = 0; i < 4; i++) {
      for (let j = 0; j < 4; j++) {
        let sum = 0;
        for (let k = 0; k < 4; k++) sum += b[i * 4 + k] * a[k * 4 + j];
        c[i * 4 + j] = sum;
      }
    }
    return c;
  }
  function from2D(a, b, c, d, e, f) { return [a, b, 0, 0, c, d, 0, 0, 0, 0, 1, 0, e, f, 0, 1]; }
  function translation(x, y, z) { return [1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, x, y, z, 1]; }
  function scaling(x, y, z) { return [x, 0, 0, 0, 0, y, 0, 0, 0, 0, z, 0, 0, 0, 0, 1]; }
  const RAD = MathC.PI / 180;
  function axisRotation(x, y, z, degrees) {
    const len = MathC.hypot(x, y, z);
    if (len === 0) return IDENTITY.slice();
    x /= len; y /= len; z /= len;
    const angle = degrees * RAD;
    // Rotations about a major axis use sin and cos directly, as Chrome does.
    const cos = MathC.cos(angle), sin = MathC.sin(angle);
    if (x === 0 && y === 0) {
      const s = z > 0 ? sin : -sin;
      return [cos, s, 0, 0, -s, cos, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1];
    }
    if (y === 0 && z === 0) {
      const s = x > 0 ? sin : -sin;
      return [1, 0, 0, 0, 0, cos, s, 0, 0, -s, cos, 0, 0, 0, 0, 1];
    }
    if (x === 0 && z === 0) {
      const s = y > 0 ? sin : -sin;
      return [cos, 0, -s, 0, 0, 1, 0, 0, s, 0, cos, 0, 0, 0, 0, 1];
    }
    const sc = MathC.sin(angle / 2) * MathC.cos(angle / 2);
    const sq = MathC.sin(angle / 2) ** 2;
    return [
      1 - 2 * (y * y + z * z) * sq, 2 * (x * y * sq + z * sc), 2 * (x * z * sq - y * sc), 0,
      2 * (x * y * sq - z * sc), 1 - 2 * (x * x + z * z) * sq, 2 * (y * z * sq + x * sc), 0,
      2 * (x * z * sq + y * sc), 2 * (y * z * sq - x * sc), 1 - 2 * (x * x + y * y) * sq, 0,
      0, 0, 0, 1,
    ];
  }
  function invert(m) {
    const [a00, a01, a02, a03, a10, a11, a12, a13, a20, a21, a22, a23, a30, a31, a32, a33] = m;
    const b00 = a00 * a11 - a01 * a10, b01 = a00 * a12 - a02 * a10, b02 = a00 * a13 - a03 * a10;
    const b03 = a01 * a12 - a02 * a11, b04 = a01 * a13 - a03 * a11, b05 = a02 * a13 - a03 * a12;
    const b06 = a20 * a31 - a21 * a30, b07 = a20 * a32 - a22 * a30, b08 = a20 * a33 - a23 * a30;
    const b09 = a21 * a32 - a22 * a31, b10 = a21 * a33 - a23 * a31, b11 = a22 * a33 - a23 * a32;
    const det = b00 * b11 - b01 * b10 + b02 * b09 + b03 * b08 - b04 * b07 + b05 * b06;
    if (det === 0 || !isFinite(det)) return null;
    const k = 1 / det;
    return [
      (a11 * b11 - a12 * b10 + a13 * b09) * k, (a02 * b10 - a01 * b11 - a03 * b09) * k,
      (a31 * b05 - a32 * b04 + a33 * b03) * k, (a22 * b04 - a21 * b05 - a23 * b03) * k,
      (a12 * b08 - a10 * b11 - a13 * b07) * k, (a00 * b11 - a02 * b08 + a03 * b07) * k,
      (a32 * b02 - a30 * b05 - a33 * b01) * k, (a20 * b05 - a22 * b02 + a23 * b01) * k,
      (a10 * b10 - a11 * b08 + a13 * b06) * k, (a01 * b08 - a00 * b10 - a03 * b06) * k,
      (a30 * b04 - a31 * b02 + a33 * b00) * k, (a21 * b02 - a20 * b04 - a23 * b00) * k,
      (a11 * b07 - a10 * b09 - a12 * b06) * k, (a00 * b09 - a01 * b07 + a02 * b06) * k,
      (a31 * b01 - a30 * b03 - a32 * b00) * k, (a20 * b03 - a21 * b01 + a22 * b00) * k,
    ];
  }
  function invert2D(m) {
    const a = m[0], b = m[1], c = m[4], d = m[5], e = m[12], f = m[13];
    const det = a * d - b * c;
    if (det === 0 || !isFinite(det)) return null;
    return from2D(d / det, -b / det, -c / det, a / det, (c * f - d * e) / det, (b * e - a * f) / det);
  }
  const NAMES_3D = ['m13', 'm14', 'm23', 'm24', 'm31', 'm32', 'm34', 'm43'];
  // DOMMatrixInit "validate and fixup", then the matrix it describes.
  function fixup(init, only2D) {
    const o = dict(init);
    const pairs = [['a', 'm11', 0], ['b', 'm12', 1], ['c', 'm21', 4], ['d', 'm22', 5], ['e', 'm41', 12], ['f', 'm42', 13]];
    const m = IDENTITY.slice();
    for (const [short, long, index] of pairs) {
      const s = o[short] === undefined ? undefined : +o[short];
      const l = o[long] === undefined ? undefined : +o[long];
      if (s !== undefined && l !== undefined && !(s === l || (s !== s && l !== l))) {
        throw new TypeErrorC(`The '${short}' property should equal the '${long}' property.`);
      }
      const v = l !== undefined ? l : s;
      if (v !== undefined) m[index] = v;
    }
    let is2D = o.is2D === undefined ? undefined : !!o.is2D;
    if (only2D) return { m, is2D: true };
    const index3D = { m13: 2, m14: 3, m23: 6, m24: 7, m31: 8, m32: 9, m34: 11, m43: 14 };
    let flat = true;
    for (const name of NAMES_3D) {
      if (o[name] !== undefined) {
        const v = +o[name];
        m[index3D[name]] = v;
        if (v !== 0) flat = false;
      }
    }
    for (const [name, index] of [['m33', 10], ['m44', 15]]) {
      if (o[name] !== undefined) {
        const v = +o[name];
        m[index] = v;
        if (v !== 1) flat = false;
      }
    }
    if (is2D === true && !flat) throw new TypeErrorC('The is2D member is set to true but the input matrix is a 3d matrix.');
    if (is2D === undefined) is2D = flat;
    return { m, is2D };
  }
  function matrixFromInit(init) {
    if (matrixState.has(init)) return matrixState.get(init).m;
    return fixup(init, false).m;
  }

  function parseTransform(text) {
    if (natives.worker) throw new TypeErrorC('CSS transform strings require a Window.');
    if (text === '') return { m: IDENTITY.slice(), is2D: true };
    const parsed = natives.parseTransform(text);
    if (!parsed) throw domError('SyntaxError', `Failed to parse '${text}'.`);
    return { m: parsed[0], is2D: parsed[1] };
  }
  function initToState(init) {
    if (init === undefined) return { m: IDENTITY.slice(), is2D: true };
    if (typeof init === 'string') return parseTransform(init);
    if (init !== null && typeof init === 'object' && typeof init[Symbol.iterator] === 'function') {
      const values = Array.from(init, (v) => +v);
      if (values.length === 6) return { m: from2D(...values), is2D: true };
      if (values.length === 16) return { m: values, is2D: false };
      throw new TypeErrorC(`The sequence must contain 6 elements for a 2D matrix or 16 elements for a 3D matrix.`);
    }
    return parseTransform(String(init));
  }

  function number(v, fallback) { return v === undefined ? fallback : +v; }
  class DOMMatrixReadOnly {
    constructor(init = undefined) {
      const s = initToState(init);
      matrixState.set(this, s);
    }
    static fromMatrix(other = {}) { const s = fixup(other, false); return make(DOMMatrixReadOnly, s.m, s.is2D); }
    static fromFloat32Array(array) { return fromArray(DOMMatrixReadOnly, array, Float32ArrayC); }
    static fromFloat64Array(array) { return fromArray(DOMMatrixReadOnly, array, Float64ArrayC); }
    get a() { return st(this).m[0]; }
    get b() { return st(this).m[1]; }
    get c() { return st(this).m[4]; }
    get d() { return st(this).m[5]; }
    get e() { return st(this).m[12]; }
    get f() { return st(this).m[13]; }
    get is2D() { return st(this).is2D; }
    get isIdentity() { const m = st(this).m; return m.every((v, i) => v === IDENTITY[i]); }
    translate(tx = 0, ty, tz) { return copy(this).translateSelf(tx, ty, tz); }
    scale(sx = 1, sy, sz, ox, oy, oz) { return copy(this).scaleSelf(sx, sy, sz, ox, oy, oz); }
    scaleNonUniform(sx = 1, sy = 1) { return copy(this).scaleSelf(sx, sy, 1, 0, 0, 0); }
    scale3d(scale = 1, ox, oy, oz) { return copy(this).scale3dSelf(scale, ox, oy, oz); }
    rotate(rx = 0, ry, rz) { return copy(this).rotateSelf(rx, ry, rz); }
    rotateFromVector(x = 0, y) { return copy(this).rotateFromVectorSelf(x, y); }
    rotateAxisAngle(x = 0, y, z, angle) { return copy(this).rotateAxisAngleSelf(x, y, z, angle); }
    skewX(sx = 0) { return copy(this).skewXSelf(sx); }
    skewY(sy = 0) { return copy(this).skewYSelf(sy); }
    multiply(other = {}) { return copy(this).multiplySelf(other); }
    flipX() { const s = st(this); return make(DOMMatrix, multiply(s.m, scaling(-1, 1, 1)), s.is2D); }
    flipY() { const s = st(this); return make(DOMMatrix, multiply(s.m, scaling(1, -1, 1)), s.is2D); }
    inverse() { return copy(this).invertSelf(); }
    transformPoint(point = {}) {
      const o = dict(point);
      return transformPoint(st(this).m, number(o.x, 0), number(o.y, 0), number(o.z, 0), number(o.w, 1));
    }
    toFloat32Array() { return new Float32ArrayC(st(this).m); }
    toFloat64Array() { return new Float64ArrayC(st(this).m); }
    toJSON() {
      st(this);
      const json = {};
      for (const name of MATRIX_ATTRIBUTES) json[name] = this[name];
      return json;
    }
    toString() {
      const s = st(this);
      if (!s.m.every(isFinite)) throw domError('InvalidStateError', 'Cannot be serialized with NaN or Infinity values.');
      if (s.is2D) return `matrix(${[s.m[0], s.m[1], s.m[4], s.m[5], s.m[12], s.m[13]].join(', ')})`;
      return `matrix3d(${s.m.join(', ')})`;
    }
  }
  const MATRIX_ATTRIBUTES = ['a', 'b', 'c', 'd', 'e', 'f'];
  const LONG = ['m11', 'm12', 'm13', 'm14', 'm21', 'm22', 'm23', 'm24', 'm31', 'm32', 'm33', 'm34', 'm41', 'm42', 'm43', 'm44'];
  LONG.forEach((name, index) => {
    defineProperty(DOMMatrixReadOnly.prototype, name, {
      get() { return st(this).m[index]; }, enumerable: true, configurable: true,
    });
  });
  MATRIX_ATTRIBUTES.push(...LONG, 'is2D', 'isIdentity');
  function fromArray(C, array, ArrayType) {
    if (!(array instanceof ArrayType)) throw new TypeErrorC(`The provided value is not of type '${ArrayType.name}'.`);
    if (array.length === 6) return make(C, from2D(...array), true);
    if (array.length === 16) return make(C, Array.from(array), false);
    throw new TypeErrorC('The sequence must contain 6 elements for a 2D matrix or 16 elements for a 3D matrix.');
  }
  function copy(self) { const s = st(self); return make(DOMMatrix, s.m, s.is2D); }

  class DOMMatrix extends DOMMatrixReadOnly {
    constructor(...args) { super(...args); mutableGeometry.add(this); }
    static fromMatrix(other = {}) { const s = fixup(other, false); return make(DOMMatrix, s.m, s.is2D); }
    static fromFloat32Array(array) { return fromArray(DOMMatrix, array, Float32ArrayC); }
    static fromFloat64Array(array) { return fromArray(DOMMatrix, array, Float64ArrayC); }
    multiplySelf(other = {}) {
      const s = st(this);
      const o = matrixState.has(other) ? matrixState.get(other) : fixup(other, false);
      s.m = multiply(s.m, o.m);
      if (!o.is2D) s.is2D = false;
      return this;
    }
    preMultiplySelf(other = {}) {
      const s = st(this);
      const o = matrixState.has(other) ? matrixState.get(other) : fixup(other, false);
      s.m = multiply(o.m, s.m);
      if (!o.is2D) s.is2D = false;
      return this;
    }
    translateSelf(tx = 0, ty = 0, tz = 0) {
      const s = st(this);
      tx = +tx; ty = +ty; tz = +tz;
      s.m = multiply(s.m, translation(tx, ty, tz));
      if (tz !== 0) s.is2D = false;
      return this;
    }
    scaleSelf(sx = 1, sy, sz = 1, ox = 0, oy = 0, oz = 0) {
      const s = st(this);
      sx = +sx; sy = sy === undefined ? sx : +sy; sz = +sz; ox = +ox; oy = +oy; oz = +oz;
      s.m = multiply(multiply(multiply(s.m, translation(ox, oy, oz)), scaling(sx, sy, sz)), translation(-ox, -oy, -oz));
      if (sz !== 1 || oz !== 0) s.is2D = false;
      return this;
    }
    scale3dSelf(scale = 1, ox = 0, oy = 0, oz = 0) {
      const s = st(this);
      scale = +scale; ox = +ox; oy = +oy; oz = +oz;
      s.m = multiply(multiply(multiply(s.m, translation(ox, oy, oz)), scaling(scale, scale, scale)), translation(-ox, -oy, -oz));
      if (scale !== 1) s.is2D = false;
      return this;
    }
    rotateSelf(rx = 0, ry, rz) {
      const s = st(this);
      rx = +rx;
      if (ry === undefined && rz === undefined) { rz = rx; rx = 0; ry = 0; }
      ry = ry === undefined ? 0 : +ry; rz = rz === undefined ? 0 : +rz;
      if (rx !== 0 || ry !== 0) s.is2D = false;
      s.m = multiply(multiply(multiply(s.m, axisRotation(0, 0, 1, rz)), axisRotation(0, 1, 0, ry)), axisRotation(1, 0, 0, rx));
      return this;
    }
    rotateFromVectorSelf(x = 0, y = 0) {
      const s = st(this);
      x = +x; y = +y;
      const angle = x === 0 && y === 0 ? 0 : MathC.atan2(y, x) / RAD;
      s.m = multiply(s.m, axisRotation(0, 0, 1, angle));
      return this;
    }
    rotateAxisAngleSelf(x = 0, y = 0, z = 0, angle = 0) {
      const s = st(this);
      x = +x; y = +y; z = +z;
      s.m = multiply(s.m, axisRotation(x, y, z, +angle));
      if (x !== 0 || y !== 0) s.is2D = false;
      return this;
    }
    skewXSelf(sx = 0) {
      const s = st(this);
      s.m = multiply(s.m, from2D(1, 0, MathC.tan(+sx * RAD), 1, 0, 0));
      return this;
    }
    skewYSelf(sy = 0) {
      const s = st(this);
      s.m = multiply(s.m, from2D(1, MathC.tan(+sy * RAD), 0, 1, 0, 0));
      return this;
    }
    invertSelf() {
      const s = st(this);
      // A 2D matrix is inverted as a 2D matrix (geometry-1 "invert a 2D matrix"), so m33 and m44 stay exactly 1:
      // the general 4x4 elimination leaves rounding error there.
      const inverse = s.is2D ? invert2D(s.m) : invert(s.m);
      if (inverse) s.m = inverse;
      else { s.m = s.m.map(() => NaN); s.is2D = false; }
      return this;
    }
    setMatrixValue(text) {
      const s = st(this);
      if (!arguments.length) {
        throw new TypeErrorC("Failed to execute 'setMatrixValue' on 'DOMMatrix': 1 argument required, but only 0 present.");
      }
      const parsed = parseTransform(String(text));
      s.m = parsed.m; s.is2D = parsed.is2D;
      return this;
    }
  }
  if (natives.worker) {
    delete DOMMatrix.prototype.setMatrixValue;
    delete DOMMatrixReadOnly.prototype.toString;
  }
  const SHORT_INDEX = { a: 0, b: 1, c: 4, d: 5, e: 12, f: 13 };
  for (const name of Object.keys(SHORT_INDEX)) {
    const index = SHORT_INDEX[name];
    defineProperty(DOMMatrix.prototype, name, {
      get() { return st(this).m[index]; },
      set(v) { st(this).m[index] = +v; },
      enumerable: true, configurable: true,
    });
  }
  LONG.forEach((name, index) => {
    const flatValue = index === 10 || index === 15 ? 1 : 0;
    const is3D = NAMES_3D.includes(name) || index === 10 || index === 15;
    defineProperty(DOMMatrix.prototype, name, {
      get() { return st(this).m[index]; },
      set(v) {
        const s = st(this);
        s.m[index] = +v;
        if (is3D && +v !== flatValue) s.is2D = false;
      },
      enumerable: true, configurable: true,
    });
  });
  webidl(DOMRectList, 'DOMRectList');
  webidl(DOMQuad, 'DOMQuad');
  webidl(DOMPointReadOnly, 'DOMPointReadOnly');
  webidl(DOMPoint, 'DOMPoint');
  webidl(DOMMatrixReadOnly, 'DOMMatrixReadOnly');
  webidl(DOMMatrix, 'DOMMatrix');

  // ---- Path2D ----------------------------------------------------------
  // Opcodes (canvas.rs `replay`): 0 moveTo x y, 1 lineTo x y, 2 quadraticCurveTo,
  // 3 bezierCurveTo, 4 arcTo x1 y1 x2 y2 r, 5 arc x y r start end ccw,
  // 6 ellipse x y rx ry rotation start end ccw, 7 rect x y w h, 8 closePath,
  // 9 roundRect x y w h + 8 radii, 10 push transform a b c d e f, 11 pop
  // transform, 12 SVG path data (a string).
  const paths = new WeakMap();
  function ops(self) {
    const o = paths.get(self);
    if (!o) throw new TypeErrorC('Illegal invocation');
    return o;
  }
  function allFinite(args) {
    for (let i = 0; i < args.length; i++) if (!isFinite(args[i])) return false;
    return true;
  }
  // Copies `src` onto the end of `dst` without spreading it as call
  // arguments: a long path (a chart's thousands of points) exceeds the
  // engine's argument limit.
  function append(dst, src) {
    let n = dst.length;
    for (let i = 0; i < src.length; i++) dst[n++] = src[i];
  }
  function record(self, op, args) {
    const o = ops(self);
    if (!allFinite(args)) return;
    o[o.length] = op;
    append(o, args);
  }
  let nextPathId = 1;
  class Path2D {
    constructor(path = undefined) {
      const o = [];
      o._id = nextPathId++;
      paths.set(this, o);
      if (path === undefined) return;
      if (paths.has(path)) append(o, paths.get(path));
      else append(o, [12, String(path)]);
    }
    addPath(path, transform = undefined) {
      const own = ops(this);
      const other = paths.get(path);
      if (!other) throw new TypeErrorC("Failed to execute 'addPath' on 'Path2D': parameter 1 is not of type 'Path2D'.");
      const m = fixup(transform, true).m;
      const t = [m[0], m[1], m[4], m[5], m[12], m[13]];
      if (!allFinite(t)) return;
      // `other` may be this path: copy it before it grows.
      const copy = other === own ? other.slice() : other;
      own[own.length] = 10;
      append(own, t);
      append(own, copy);
      own[own.length] = 11;
    }
    closePath() { ops(this).push(8); }
    moveTo(x, y) { record(this, 0, [+x, +y]); }
    lineTo(x, y) { record(this, 1, [+x, +y]); }
    quadraticCurveTo(cpx, cpy, x, y) { record(this, 2, [+cpx, +cpy, +x, +y]); }
    bezierCurveTo(c1x, c1y, c2x, c2y, x, y) { record(this, 3, [+c1x, +c1y, +c2x, +c2y, +x, +y]); }
    arcTo(x1, y1, x2, y2, r) {
      const args = [+x1, +y1, +x2, +y2, +r];
      if (!allFinite(args)) return;
      if (args[4] < 0) throw domError('IndexSizeError', `The radius provided (${args[4]}) is negative.`);
      record(this, 4, args);
    }
    arc(x, y, r, start, end, ccw = false) {
      const args = [+x, +y, +r, +start, +end];
      if (!allFinite(args)) return;
      if (args[2] < 0) throw domError('IndexSizeError', `The radius provided (${args[2]}) is negative.`);
      record(this, 5, [...args, ccw ? 1 : 0]);
    }
    ellipse(x, y, rx, ry, rotation, start, end, ccw = false) {
      const args = [+x, +y, +rx, +ry, +rotation, +start, +end];
      if (!allFinite(args)) return;
      if (args[2] < 0) throw domError('IndexSizeError', `The major-axis radius provided (${args[2]}) is negative.`);
      if (args[3] < 0) throw domError('IndexSizeError', `The minor-axis radius provided (${args[3]}) is negative.`);
      record(this, 6, [...args, ccw ? 1 : 0]);
    }
    rect(x, y, w, h) { record(this, 7, [+x, +y, +w, +h]); }
    roundRect(x, y, w, h, radii = 0) {
      const args = [+x, +y, +w, +h];
      const r = roundRectRadii(radii);
      if (!allFinite(args) || r === null) return;
      record(this, 9, [...args, ...r]);
    }
  }
  webidl(Path2D, 'Path2D');
  // CanvasPath roundRect(): the radii as [tl.x, tl.y, tr.x, tr.y, br.x, br.y,
  // bl.x, bl.y], or null when one is not finite (nothing is drawn).
  function roundRectRadii(radii) {
    const list = radii !== null && typeof radii === 'object' && typeof radii[Symbol.iterator] === 'function'
      ? Array.from(radii) : [radii];
    if (list.length < 1 || list.length > 4) {
      throw new RangeErrorC(`${list.length} radii provided. Between one and four radii are necessary.`);
    }
    const normalized = [];
    for (const r of list) {
      let x, y;
      if (r !== null && typeof r === 'object') { x = number(r.x, 0); y = number(r.y, 0); } else { x = y = +r; }
      if (!isFinite(x) || !isFinite(y)) return null;
      if (x < 0 || y < 0) throw new RangeErrorC(`Radius value ${x < 0 ? x : y} is negative.`);
      normalized.push([x, y]);
    }
    const [a, b = a, c = a, d = b] = normalized;
    const corners = list.length === 1 ? [a, a, a, a] : list.length === 2 ? [a, b, a, b] : list.length === 3 ? [a, b, c, b] : [a, b, c, d];
    return [].concat(...corners);
  }

  // ---- ImageData -------------------------------------------------------
  const images = new WeakMap();
  function img(self) {
    const s = images.get(self);
    if (!s) throw new TypeErrorC('Illegal invocation');
    return s;
  }
  const COLOR_SPACES = ['srgb', 'srgb-linear', 'display-p3', 'display-p3-linear'];
  // CanvasRenderingContext2DSettings converted member by member in
  // dictionary order (alpha, colorSpace, colorType, desynchronized,
  // toneMapping, willReadFrequently): the color space, followed by
  // " float16", " opaque", " tone-extended". A DOMString conversion of a Symbol throws TypeError.
  function contextSettings(options) {
    // getContext's options is `any`: a value that is not an object (false, 123, 'test', a
    // Symbol) gives the default settings, as Chromium converts it, not a TypeError (WPT
    // 2d.canvas.context.extraargs.{create,cache}).
    const d = options !== null && (typeof options === 'object' || typeof options === 'function') ? options : {};
    // `alpha` (default true): false makes an opaque canvas, the word " opaque" of the result.
    const rawAlpha = d.alpha; // (one read of the getter, in dictionary order)
    const alpha = rawAlpha === undefined ? true : !!rawAlpha;
    const raw = d.colorSpace;
    const space = raw === undefined ? 'srgb' : `${raw}`;
    if (!COLOR_SPACES.includes(space)) throw new TypeErrorC(`The provided value '${space}' is not a valid enum value of type PredefinedColorSpace.`);
    const rawType = d.colorType;
    const type = rawType === undefined ? 'unorm8' : `${rawType}`;
    if (type !== 'unorm8' && type !== 'float16') throw new TypeErrorC(`The provided value '${type}' is not a valid enum value of type CanvasColorType.`);
    const desync = !!d.desynchronized;
    const tm = dict(d.toneMapping);
    const rawMode = tm.mode;
    const mode = rawMode === undefined ? 'standard' : `${rawMode}`;
    if (mode !== 'standard' && mode !== 'extended') throw new TypeErrorC(`The provided value '${mode}' is not a valid enum value of type CanvasToneMappingMode.`);
    const willRead = !!d.willReadFrequently;
    return (type === 'float16' ? `${space} float16` : space)
      + (alpha ? '' : ' opaque')
      + (desync ? ' desync' : '')
      + (mode === 'extended' ? ' tone-extended' : '')
      + (willRead ? ' will-read' : '');
  }
  function colorSpace(settings) {
    const o = dict(settings);
    if (o.colorSpace === undefined) return 'srgb';
    const space = `${o.colorSpace}`;
    if (!COLOR_SPACES.includes(space)) throw new TypeErrorC(`The provided value '${space}' is not a valid enum value of type PredefinedColorSpace.`);
    return space;
  }
  // pyro: ImageDataPixelFormat. Float data is stored as given; canvases
  // read and write it through 8-bit conversions (unorm8Of / imageDataOf).
  const Float16ArrayC = globalThis.Float16Array;
  const u8From = Uint8ClampedArrayC.from;
  const PIXEL_FORMATS = ['rgba-unorm8', 'rgba-float16'];
  function isFloat16(data) { return !!Float16ArrayC && data instanceof Float16ArrayC; }
  // ImageDataSettings, converted member by member (colorSpace, pixelFormat).
  function imageSettings(settings) {
    const o = dict(settings);
    const rawSpace = o.colorSpace;
    const space = rawSpace === undefined ? 'srgb' : `${rawSpace}`;
    if (!COLOR_SPACES.includes(space)) throw new TypeErrorC(`The provided value '${space}' is not a valid enum value of type PredefinedColorSpace.`);
    const rawFormat = o.pixelFormat;
    const format = rawFormat === undefined ? 'rgba-unorm8' : `${rawFormat}`;
    if (!PIXEL_FORMATS.includes(format)) throw new TypeErrorC(`The provided value '${format}' is not a valid enum value of type ImageDataPixelFormat.`);
    if (format === 'rgba-float16' && !Float16ArrayC) throw new TypeErrorC('Float16Array is not supported.');
    return { space, format };
  }
  // Web IDL `unsigned long` (no [EnforceRange]): ToNumber, then modulo 2^32
  // (NaN and infinities are 0).
  function uint32(value) { return +value >>> 0; }
  // 8-bit copy of float pixel data (clamped to 0..1).
  function unorm8Of(data) { return isFloat16(data) ? apply(u8From, Uint8ClampedArrayC, [data, (v) => v * 255]) : data; }
  // Float copy of 8-bit pixel data.
  function float16Of(data) {
    const out = new Float16ArrayC(data.length);
    for (let i = 0; i < data.length; i++) out[i] = data[i] / 255;
    return out;
  }
  const MAX_PIXELS = 0x10000000;
  class ImageData {
    constructor(a, b, c = undefined, d = undefined) {
      if (arguments.length < 2) throw new TypeErrorC(`Failed to construct 'ImageData': 2 arguments required, but only ${arguments.length} present.`);
      // Web IDL converts every argument before the constructor's steps run.
      if (a instanceof Uint8ClampedArrayC || isFloat16(a)) {
        const width = uint32(b);
        const wantHeight = c === undefined ? undefined : uint32(c);
        const settings = imageSettings(d);
        if (isFloat16(a) !== (settings.format === 'rgba-float16')) {
          throw domError('InvalidStateError', 'The input data type is not compatible with the requested pixel format.');
        }
        const length = a.length;
        if (length === 0 || length % 4 !== 0) throw domError('InvalidStateError', 'The input data length is not a multiple of 4.');
        if (width === 0) throw domError('IndexSizeError', 'The source width is zero or not a number.');
        if ((length / 4) % width !== 0) throw domError('IndexSizeError', 'The input data length is not a multiple of (4 * width).');
        const height = length / 4 / width;
        if (wantHeight !== undefined && wantHeight !== height) throw domError('IndexSizeError', 'The input data length is not equal to (4 * width * height).');
        images.set(this, { width, height, data: a, colorSpace: settings.space, pixelFormat: settings.format });
        return;
      }
      const width = uint32(a), height = uint32(b);
      const settings = imageSettings(c);
      if (width === 0) throw domError('IndexSizeError', 'The source width is 0.');
      if (height === 0) throw domError('IndexSizeError', 'The source height is 0.');
      if (width * height > MAX_PIXELS) throw domError('IndexSizeError', 'The requested image size exceeds the supported range.');
      const data = settings.format === 'rgba-float16' ? new Float16ArrayC(width * height * 4) : new Uint8ClampedArrayC(width * height * 4);
      images.set(this, { width, height, data, colorSpace: settings.space, pixelFormat: settings.format });
    }
    get width() { return img(this).width; }
    get height() { return img(this).height; }
    get data() { return img(this).data; }
    get colorSpace() { return img(this).colorSpace; }
    get pixelFormat() { return img(this).pixelFormat; }
  }
  webidl(ImageData, 'ImageData');

  // ---- CanvasGradient / CanvasPattern / TextMetrics ----------------------
  // The records canvas.rs reads to paint (`paintRecord`): `version` changes
  // with every change that affects painting.
  const gradients = new WeakMap();
  const GRADIENT_COLOR_SPACES = new Set([
    'srgb', 'srgb-linear', 'display-p3', 'display-p3-linear', 'a98-rgb',
    'prophoto-rgb', 'rec2020', 'lab', 'oklab', 'xyz', 'xyz-d50', 'xyz-d65',
    'hsl', 'hwb', 'lch', 'oklch',
  ]);
  const HUE_INTERPOLATION_METHODS = new Set(['shorter', 'longer', 'increasing', 'decreasing']);
  class CanvasGradient {
    constructor() {
      const token = arguments[0], kind = arguments[1], args = arguments[2];
      if (token !== secret) throw illegal();
      gradients.set(this, {
        kind, args, stops: [], nonLegacy: false, version: 0,
        colorInterpolationMethod: null, hueInterpolationMethod: 'shorter',
      });
    }
    get colorInterpolationMethod() {
      const g = gradients.get(this);
      if (!g) throw new TypeErrorC('Illegal invocation');
      return g.colorInterpolationMethod ?? 'srgb';
    }
    set colorInterpolationMethod(value) {
      const g = gradients.get(this);
      if (!g) throw new TypeErrorC('Illegal invocation');
      const v = String(value);
      if (GRADIENT_COLOR_SPACES.has(v)) {
        g.colorInterpolationMethod = v;
        g.version++;
      }
    }
    get hueInterpolationMethod() {
      const g = gradients.get(this);
      if (!g) throw new TypeErrorC('Illegal invocation');
      return g.hueInterpolationMethod;
    }
    set hueInterpolationMethod(value) {
      const g = gradients.get(this);
      if (!g) throw new TypeErrorC('Illegal invocation');
      const v = String(value);
      if (HUE_INTERPOLATION_METHODS.has(v)) {
        g.hueInterpolationMethod = v;
        g.version++;
      }
    }
    addColorStop(offset, color) {
      const g = gradients.get(this);
      if (!g) throw new TypeErrorC('Illegal invocation');
      if (arguments.length < 2) throw new TypeErrorC(`Failed to execute 'addColorStop' on 'CanvasGradient': 2 arguments required, but only ${arguments.length} present.`);
      const o = finite(offset, "The provided double value");
      if (o < 0 || o > 1) throw domError('IndexSizeError', `The provided value (${o}) is outside the range (0.0, 1.0).`);
      const parsed = parseStopColor(String(color));
      if (parsed === null) throw domError('SyntaxError', `The value provided ('${color}') could not be parsed as a color.`);
      // A stop in a non-legacy color syntax makes the gradient interpolate in Oklab.
      if (!parsed[1]) g.nonLegacy = true;
      g.stops.push(o, parsed[0]);
      g.version++;
    }
  }
  webidl(CanvasGradient, 'CanvasGradient');
  // `image` is the native handle of the pixels captured at creation.
  const patterns = new WeakMap();
  class CanvasPattern {
    constructor() {
      const token = arguments[0], repetition = arguments[1], image = arguments[2];
      if (token !== secret) throw illegal();
      patterns.set(this, { repetition, image, transform: [1, 0, 0, 1, 0, 0], version: 0, stops: null });
    }
    setTransform(transform = undefined) {
      const p = patterns.get(this);
      if (!p) throw new TypeErrorC('Illegal invocation');
      const m = fixup(transform, true).m;
      p.transform = [m[0], m[1], m[4], m[5], m[12], m[13]];
      p.version++;
    }
  }
  webidl(CanvasPattern, 'CanvasPattern');

  // ---- ImageBitmap / createImageBitmap ---------------------------------
  // `image` is the native handle of the pixels (canvas.rs); `close()` drops
  // it, so the pixels go with the next collection.
  const bitmaps = new WeakMap();
  function bm(self) {
    const b = bitmaps.get(self);
    if (!b) throw new TypeErrorC('Illegal invocation');
    return b;
  }
  class ImageBitmap {
    constructor() {
      const token = arguments[0], image = arguments[1], width = arguments[2], height = arguments[3];
      if (token !== secret) throw illegal();
      bitmaps.set(this, { image, width, height });
    }
    get width() { const b = bm(this); return b.image ? b.width : 0; }
    get height() { const b = bm(this); return b.image ? b.height : 0; }
    close() { bm(this).image = null; }
  }
  webidl(ImageBitmap, 'ImageBitmap');
  function newBitmap(made) { return new ImageBitmap(secret, made[0], made[1], made[2]); }

  // ---- ImageBitmapRenderingContext -------------------------------------
  // getContext('bitmaprenderer') of a <canvas> (made through canvas.rs,
  // which keeps it on the element) or of an OffscreenCanvas. Its output is
  // the last ImageBitmap transferred to it, at that bitmap's size (`image`:
  // the bitmap's native handle), or transparent black of the canvas's size
  // (`image` null).
  const renderers = new WeakMap();
  function rc(self) {
    const r = renderers.get(self);
    if (!r) throw new TypeErrorC('Illegal invocation');
    return r;
  }
  class ImageBitmapRenderingContext {
    constructor() {
      const token = arguments[0], canvas = arguments[1];
      if (token !== secret) throw illegal();
      renderers.set(this, { canvas, image: null, width: 0, height: 0 });
    }
    get canvas() { return rc(this).canvas; }
    transferFromImageBitmap(bitmap) {
      const r = rc(this);
      if (arguments.length < 1) throw new TypeErrorC(`Failed to execute 'transferFromImageBitmap' on 'ImageBitmapRenderingContext': 1 argument required, but only 0 present.`);
      // ImageBitmap? : null (or undefined) resets the output to transparent black.
      if (bitmap === null || bitmap === undefined) {
        r.image = null;
        if (natives.updateBitmapRenderer) natives.updateBitmapRenderer(r.canvas, null);
        return;
      }
      const b = bitmaps.get(bitmap);
      if (!b) throw new TypeErrorC(`Failed to execute 'transferFromImageBitmap' on 'ImageBitmapRenderingContext': parameter 1 is not of type 'ImageBitmap'.`);
      if (!b.image) throw domError('InvalidStateError', 'The input ImageBitmap has been detached');
      r.image = b.image;
      r.width = b.width;
      r.height = b.height;
      // The bitmap is transferred: detached (width and height read 0).
      b.image = null;
      if (natives.updateBitmapRenderer) natives.updateBitmapRenderer(r.canvas, r.image);
    }
  }
  webidl(ImageBitmapRenderingContext, 'ImageBitmapRenderingContext');
  // [handle, width, height] of what a renderer shows, or null (transparent black).
  function rendererImage(ctx) {
    const r = renderers.get(ctx);
    return r && r.image ? [r.image, r.width, r.height] : null;
  }
  const PromiseC = Promise;
  // HTML: createImageBitmap snapshots its source now and resolves (or, for
  // a Blob that does not decode, rejects) in a later task.
  const setTimeoutC = globalThis.setTimeout;
  const queueTask = (f) => {
    try { setTimeoutC(f, 0); } catch (e) { /* the global is closing */ }
  };
  function createImageBitmap(image, sx, sy, sw, sh, options) {
    try {
      if (arguments.length < 1) throw new TypeErrorC(`Failed to execute 'createImageBitmap' on 'Window': 1 argument required, but only 0 present.`);
      let crop = null;
      if (arguments.length >= 5) {
        const raw = [+sx, +sy, +sw, +sh];
        if (!isFinite(raw[0]) || !isFinite(raw[1]) || !isFinite(raw[2]) || !isFinite(raw[3])) {
          throw new TypeErrorC(`Failed to execute 'createImageBitmap' on 'Window': The provided crop rect is not finite.`);
        }
        crop = [raw[0] | 0, raw[1] | 0, raw[2] | 0, raw[3] | 0];
        if (crop[2] === 0 || crop[3] === 0) throw new RangeErrorC(`The crop rect ${crop[2] === 0 ? 'width' : 'height'} is 0.`);
      } else if (arguments.length > 2) {
        throw new TypeErrorC(`Failed to execute 'createImageBitmap' on 'Window': Overload resolution failed.`);
      } else {
        options = sx;
      }
      const o = dict(options);
      const rw = o.resizeWidth === undefined ? 0 : +o.resizeWidth >>> 0;
      const rh = o.resizeHeight === undefined ? 0 : +o.resizeHeight >>> 0;
      if ((o.resizeWidth !== undefined && rw === 0) || (o.resizeHeight !== undefined && rh === 0)) {
        throw domError('InvalidStateError', 'The resize width or height is 0.');
      }
      const flip = o.imageOrientation === 'flipY';
      const ignoreExif = o.imageOrientation === 'none';
      const smooth = o.resizeQuality !== 'pixelated';
      const colorSpaceConversion = o.colorSpaceConversion !== 'none';
      let made;
      try {
        made = natives.makeBitmap(image, crop, rw, rh, flip, smooth, colorSpaceConversion, ignoreExif);
      } catch (e) {
        if (!natives.isBlob(image)) throw e;
        return new PromiseC((resolve, reject) => queueTask(() => reject(e)));
      }
      return new PromiseC((resolve) => queueTask(() => resolve(newBitmap(made))));
    } catch (e) {
      return PromiseC.reject(e);
    }
  }
  // An image argument that is not an element as canvas.rs takes it, or null:
  // [0, handle] for an ImageBitmap, [1, context or null, width, height] for
  // an OffscreenCanvas, [2, data, width, height, colorSpace] for an ImageData (only
  // where `imageData` allows it), [3, blob] for a Blob.
  function sourceOf(image, imageData) {
    const b = bitmaps.get(image);
    if (b) {
      if (!b.image) throw domError('InvalidStateError', 'The image source is detached.');
      return [0, b.image];
    }
    const o = offscreens.get(image);
    if (o) {
      if (o.detached) throw domError('InvalidStateError', 'The image source is detached.');
      // A bitmaprenderer canvas is its bitmap (at the bitmap's size), or transparent black.
      const shown = o.renderer ? rendererImage(o.renderer) : null;
      if (shown) return [0, shown[0]];
      return [1, o.context, o.width, o.height];
    }
    // pyro: a CSSImageValue (Typed OM) draws the image its url() names, once loaded.
    const CSSImageValueC = globalThis.CSSImageValue;
    if (typeof CSSImageValueC === 'function' && image instanceof CSSImageValueC) return [4, String(image)];
    if (imageData) {
      const d = images.get(image);
      if (d) {
        return isFloat16(d.data)
          ? [2, unorm8Of(d.data), d.width, d.height, d.colorSpace, new Float32Array(d.data)]
          : [2, d.data, d.width, d.height, d.colorSpace];
      }
      if (natives.isBlob(image)) return [3, image];
    }
    return null;
  }

  // ---- OffscreenCanvas -------------------------------------------------
  // Its native 2D context (canvas.rs) draws into the offscreen bitmap.
  // `placeholder` is the native handle of the `<canvas>` it shows on (made
  // by `transferControlToOffscreen`), or null. A transferred OffscreenCanvas
  // is detached: its size reads 0 and using it throws InvalidStateError.
  const offscreens = new WeakMap();
  function oc(self) {
    const o = offscreens.get(self);
    if (!o) throw new TypeErrorC('Illegal invocation');
    return o;
  }
  function live(self) {
    const o = oc(self);
    if (o.detached) throw domError('InvalidStateError', 'OffscreenCanvas object is detached.');
    return o;
  }
  function offscreenSize(value, what) {
    // [EnforceRange] unsigned long long.
    const n = MathC.trunc(+value);
    if (!isFinite(n) || n < 0 || n > NumberC.MAX_SAFE_INTEGER) {
      throw new TypeErrorC(`Value is outside the 'unsigned long long' value range (${what}).`);
    }
    return n;
  }
  class OffscreenCanvas extends EventTargetC {
    constructor(width, height) {
      if (arguments.length < 2) throw new TypeErrorC(`Failed to construct 'OffscreenCanvas': 2 arguments required, but only ${arguments.length} present.`);
      const w = offscreenSize(width, 'width');
      const h = offscreenSize(height, 'height');
      super();
      offscreens.set(this, { width: w, height: h, context: null, renderer: null, webgl: null, webglKind: null, webglPlaceholder: null, detached: false, placeholder: null, lang: natives.inheritedLang(), rtl: false, handlers: {} });
    }
    get width() { return oc(this).width; }
    set width(v) { const o = live(this); o.width = offscreenSize(v, 'width'); if (o.context) natives.resizeContext(o.context, o.width, o.height); if (o.webglPlaceholder) natives.resizeContext(o.webglPlaceholder, o.width, o.height); }
    get height() { return oc(this).height; }
    set height(v) { const o = live(this); o.height = offscreenSize(v, 'height'); if (o.context) natives.resizeContext(o.context, o.width, o.height); if (o.webglPlaceholder) natives.resizeContext(o.webglPlaceholder, o.width, o.height); }
    get oncontextlost() { return oc(this).handlers.contextlost ?? null; }
    set oncontextlost(v) {
      const o = oc(this);
      const had = o.handlers.contextlost !== undefined;
      o.handlers.contextlost = typeof v === 'function' || (v !== null && typeof v === 'object') ? v : null;
      if (!had) apply(addEventListenerF, this, ['contextlost', (e) => { const h = o.handlers.contextlost; if (typeof h === 'function') return apply(h, this, [e]); }]);
    }
    get oncontextrestored() { return oc(this).handlers.contextrestored ?? null; }
    set oncontextrestored(v) {
      const o = oc(this);
      const had = o.handlers.contextrestored !== undefined;
      o.handlers.contextrestored = typeof v === 'function' || (v !== null && typeof v === 'object') ? v : null;
      if (!had) apply(addEventListenerF, this, ['contextrestored', (e) => { const h = o.handlers.contextrestored; if (typeof h === 'function') return apply(h, this, [e]); }]);
    }
    getContext(type, options = undefined) {
      const o = oc(this);
      if (arguments.length < 1) throw new TypeErrorC(`Failed to execute 'getContext' on 'OffscreenCanvas': 1 argument required, but only 0 present.`);
      type = String(type);
      if (!['2d', 'webgl', 'webgl2', 'bitmaprenderer', 'webgpu'].includes(type)) {
        throw new TypeErrorC(`Failed to execute 'getContext' on 'OffscreenCanvas': The provided value '${type}' is not a valid enum value of type OffscreenRenderingContextType.`);
      }
      if (o.detached) throw domError('InvalidStateError', 'OffscreenCanvas object is detached.');
      // One context per canvas: another type than the first one asked for is null.
      if (type === 'bitmaprenderer') {
        if (o.context || o.webgl) return null;
        if (!o.renderer) o.renderer = new ImageBitmapRenderingContext(secret, this);
        return o.renderer;
      }
      if (type === 'webgl' || type === 'webgl2') {
        if (o.context || o.renderer) return null;
        if (o.webgl) return o.webglKind === type ? o.webgl : null;
        o.webgl = natives.offscreenWebGLContext(this, type === 'webgl2', options);
        o.webglKind = type;
        if (o.placeholder && !o.webglPlaceholder) {
          o.webglPlaceholder = natives.offscreenContext(this, o.width, o.height, o.placeholder, 'srgb', o.lang, o.rtl);
        }
        return o.webgl;
      }
      if (type !== '2d' || o.renderer || o.webgl) return null;
      // CanvasRenderingContext2DSettings, converted on every call (the
      // argument of a cached context is converted and then ignored).
      const space = contextSettings(options);
      if (!o.context) {
        o.context = natives.offscreenContext(this, o.width, o.height, o.placeholder, space, o.lang, o.rtl);
      }
      return o.context;
    }
    // HTML-in-Canvas: the size of an ElementImage of the canvas this OffscreenCanvas took the control of.
    getElementImageDefaultSize(image) {
      const o = oc(this);
      if (arguments.length < 1) throw new TypeErrorC(`Failed to execute 'getElementImageDefaultSize' on 'OffscreenCanvas': 1 argument required, but only 0 present.`);
      if (o.detached) throw domError('InvalidStateError', 'OffscreenCanvas object is detached.');
      return natives.offscreenElementImageSize(o.placeholder, image);
    }
    updateElementGeometry(element, options) {
      const o = oc(this);
      if (arguments.length < 1) throw new TypeErrorC(`Failed to execute 'updateElementGeometry' on 'OffscreenCanvas': 1 argument required, but only 0 present.`);
      if (o.detached) throw domError('InvalidStateError', 'OffscreenCanvas object is detached.');
      natives.offscreenUpdateElementGeometry(o.placeholder, element, options);
    }
    clearElementGeometry(element) {
      const o = oc(this);
      if (arguments.length < 1) throw new TypeErrorC(`Failed to execute 'clearElementGeometry' on 'OffscreenCanvas': 1 argument required, but only 0 present.`);
      if (o.detached) throw domError('InvalidStateError', 'OffscreenCanvas object is detached.');
      natives.offscreenClearElementGeometry(o.placeholder, element);
    }
    transferToImageBitmap() {
      const o = oc(this);
      if (o.detached) throw domError('InvalidStateError', 'Cannot transfer an ImageBitmap from a detached OffscreenCanvas');
      // A bitmaprenderer gives its bitmap away and shows transparent black after.
      if (o.renderer) {
        const r = renderers.get(o.renderer);
        const made = r.image ? [r.image, r.width, r.height] : natives.blankBitmap(o.width, o.height);
        r.image = null;
        return newBitmap(made);
      }
      if (o.webgl) {
        return newBitmap(natives.transferWebGL(o.webgl, o.width, o.height));
      }
      if (!o.context) throw domError('InvalidStateError', 'Cannot transfer an ImageBitmap from an OffscreenCanvas with no context');
      return newBitmap(natives.transferContext(o.context));
    }
    convertToBlob(options = undefined) {
      try {
        const o = oc(this);
        if (o.detached) throw domError('InvalidStateError', 'OffscreenCanvas object is detached.');
        if (o.width === 0 || o.height === 0) throw domError('IndexSizeError', 'The canvas has no pixels.');
        const d = dict(options);
        const type = d.type === undefined ? 'image/png' : String(d.type);
        const quality = d.quality === undefined ? undefined : +d.quality;
        if (o.renderer) {
          const shown = rendererImage(o.renderer);
          return PromiseC.resolve(natives.encodeImage(shown ? shown[0] : null, o.width, o.height, type, quality));
        }
        return PromiseC.resolve(natives.encodeContext(o.context, o.width, o.height, type, quality));
      } catch (e) {
        return PromiseC.reject(e);
      }
    }
    get oncontextlost() { return oc(this).handlers.contextlost?.value ?? null; }
    set oncontextlost(v) { setOffscreenHandler(this, 'contextlost', v); }
    get oncontextrestored() { return oc(this).handlers.contextrestored?.value ?? null; }
    set oncontextrestored(v) { setOffscreenHandler(this, 'contextrestored', v); }
  }
  function setOffscreenHandler(self, type, value) {
    const o = oc(self);
    const old = o.handlers[type];
    if (!value || (typeof value !== 'object' && typeof value !== 'function')) {
      if (old) apply(ocUnlisten, self, [type, old.listener]);
      delete o.handlers[type];
    } else if (old) {
      old.value = value;
    } else {
      const h = { value, listener(e) { if (typeof h.value === 'function') return h.value.call(this, e); } };
      o.handlers[type] = h;
      apply(ocListen, self, [type, h.listener]);
    }
  }
  webidl(OffscreenCanvas, 'OffscreenCanvas');
  const metrics = new WeakMap();
  const METRICS = [
    'width', 'actualBoundingBoxLeft', 'actualBoundingBoxRight', 'fontBoundingBoxAscent', 'fontBoundingBoxDescent',
    'actualBoundingBoxAscent', 'actualBoundingBoxDescent', 'emHeightAscent', 'emHeightDescent', 'hangingBaseline',
    'alphabeticBaseline', 'ideographicBaseline',
  ];
  // ---- Text clusters, hit testing and ShapedText (canvas text API) ---------------------
  // A measurement keeps `snap`, what canvas.rs `text_snapshot` made of the text and the context's
  // text state when it was taken: [text, family, size, weight, italic, letterSpacing, wordSpacing,
  // lang, variantCaps, kerning, rtl (the resolved direction), align (resolved to left|center|right),
  // baseline, font, textAlign as set]. The text is
  // shaped again (`natives.textAnalysis`) the first time one of the methods below needs the
  // clusters of the line, so measureText on its own costs what it did.
  const snapshots = new WeakMap();
  const analyses = new WeakMap();
  const clusterParts = new WeakMap();
  const shapedTexts = new WeakMap();
  const TEXT_ALIGNS = ['start', 'end', 'left', 'right', 'center'];
  const TEXT_BASELINES = ['top', 'hanging', 'middle', 'alphabetic', 'ideographic', 'bottom'];
  // The line of a snapshot: its clusters in visual order (`visual`, each with its index `vi`) and
  // in logical order (`logical`), the font's ascent and descent and the baselines, and `dx`, where
  // the line starts relative to the point its alignment names.
  function analysis(snap) {
    let a = analyses.get(snap);
    if (a) return a;
    const v = natives.textAnalysis(snap);
    const visual = [];
    for (let i = 0, n = v[5]; i < n; i++) {
      const o = 6 + i * 10;
      visual.push({ vi: i, start: v[o], end: v[o + 1], x: v[o + 2], width: v[o + 3], rtl: v[o + 4] !== 0, run: v[o + 5],
        ink: v[o + 6] === v[o + 6] ? [v[o + 6], v[o + 7], v[o + 8], v[o + 9]] : null });
    }
    const frac = snap[11] === 'center' ? 0.5 : snap[11] === 'right' ? 1 : 0;
    a = { snap, width: v[0], ascent: v[1], descent: v[2], hanging: v[3], ideographic: v[4], visual,
      logical: visual.slice().sort((p, q) => p.start - q.start), length: snap[0].length, dx: -v[0] * frac };
    analyses.set(snap, a);
    return a;
  }
  // How far below the alphabetic baseline baseline `b` is (canvas.rs `baseline_shift`).
  function baselineShift(a, b) {
    switch (b) {
      case 'top': return a.ascent;
      case 'hanging': return a.hanging;
      case 'middle': return (a.ascent - a.descent) / 2;
      case 'ideographic': return a.ideographic;
      case 'bottom': return -a.descent;
      default: return 0;
    }
  }
  function alignFraction(snap, align) {
    if (align === 'center') return 0.5;
    if (align === 'right') return 1;
    if (align === 'start') return snap[10] ? 1 : 0;
    if (align === 'end') return snap[10] ? 0 : 1;
    return 0;
  }
  // Web IDL [EnforceRange] unsigned long.
  function ulong(value, what) {
    const n = +value;
    if (!isFinite(n)) throw new TypeErrorC(`${what} is not a finite number.`);
    const t = MathC.trunc(n);
    if (t < 0 || t > 4294967295) throw new TypeErrorC(`${what} is outside the range of an unsigned long.`);
    return t;
  }
  // The `start` and `end` of a call: both missing for the whole text where `optional`; an
  // IndexSizeError when they name text the line lacks (a selection may start at its end).
  function indexRange(a, args, method, optional, selection) {
    if (!optional && args.length < 2) throw new TypeErrorC(`Failed to execute '${method}': 2 arguments required, but only ${args.length} present.`);
    if (optional && args[0] === undefined && args[1] === undefined) return [0, a.length];
    const start = args[0] === undefined ? 0 : ulong(args[0], 'start');
    const end = args[1] === undefined ? a.length : ulong(args[1], 'end');
    if (end > a.length || (selection ? start > a.length : start > end)) {
      throw domError('IndexSizeError', `Failed to execute '${method}': The provided index is out of range.`);
    }
    return [start, end];
  }
  function overlapping(a, start, end) {
    return a.logical.filter((c) => c.start < end && c.end > start);
  }
  function inkRect(list) {
    let r = null;
    for (const c of list) {
      if (!c.ink) continue;
      r = r ? [MathC.min(r[0], c.ink[0]), MathC.min(r[1], c.ink[1]), MathC.max(r[2], c.ink[2]), MathC.max(r[3], c.ink[3])] : c.ink.slice();
    }
    return r;
  }
  // The caret at UTF-16 offset `i`, as an x on the line.
  function caretX(a, i) {
    for (const c of a.visual) if (c.start === i && c.end > c.start) return c.rtl ? c.x + c.width : c.x;
    for (const c of a.visual) if (c.end === i && c.end > c.start) return c.rtl ? c.x : c.x + c.width;
    for (const c of a.visual) if (c.start < i && i < c.end) return c.rtl ? c.x + c.width : c.x;
    return 0;
  }
  // The offset of the caret nearest to `x` on the line (the middle of a cluster belongs to its
  // leading side); beyond the line, the caret at the edge of its first or last cluster.
  function indexAt(a, x) {
    const v = a.visual;
    if (!v.length) return 0;
    const first = v[0], last = v[v.length - 1];
    if (x < first.x) return first.rtl ? first.end : first.start;
    if (x >= last.x + last.width) return last.rtl ? last.start : last.end;
    for (const c of v) {
      if (x < c.x + c.width) return ((x - c.x <= c.width / 2) !== c.rtl) ? c.start : c.end;
    }
    return last.rtl ? last.start : last.end;
  }
  function boundingBox(a, start, end) {
    const r = inkRect(start === 0 && end === a.length ? a.logical : overlapping(a, start, end));
    const shift = baselineShift(a, a.snap[12]);
    return r ? new DOMRect(a.dx + r[0], r[1] + shift, r[2] - r[0], r[3] - r[1]) : new DOMRect(a.dx, shift, 0, 0);
  }
  // The rectangles of a selection of the text: one per visually contiguous stretch, as high as the
  // font's ascent and descent. A selection that ends before it starts is the empty one at its end.
  function selectionRects(a, args, method) {
    const [s, e] = indexRange(a, args, method, false, true);
    const start = MathC.min(s, e);
    const top = baselineShift(a, a.snap[12]) - a.ascent;
    const height = a.ascent + a.descent;
    const frac = a.snap[11] === 'center' ? 0.5 : a.snap[11] === 'right' ? 1 : 0;
    let visualWidth = 0;
    for (const c of a.visual) visualWidth += c.width;
    const dx = -visualWidth * frac;
    if (start === e) return [new DOMRect(dx + caretX(a, e), top, 0, height)];
    const stretches = [];
    for (const c of overlapping(a, start, e).sort((p, q) => p.x - q.x || p.width - q.width)) {
      const last = stretches[stretches.length - 1];
      // A rectangle for each visually contiguous stretch (absorbing 0-width controls inside it).
      if (last && c.x >= last.left - 0.01 && c.x <= last.right + 0.01) last.right = MathC.max(last.right, c.x + c.width);
      else stretches.push({ left: c.x, right: c.x + c.width });
    }
    return stretches.map((r) => new DOMRect(dx + r.left, top, r.right - r.left, height));
  }
  // The values of the TextMetrics of the clusters `list` taken as a text of their own.
  function rangeMetrics(a, list) {
    const snap = a.snap;
    let width = 0, from = Infinity;
    for (const c of list) { width += c.width; from = MathC.min(from, c.x); }
    const dx = -width * (snap[11] === 'center' ? 0.5 : snap[11] === 'right' ? 1 : 0);
    const ink = inkRect(list) || [from, 0, from, 0];
    const shift = baselineShift(a, snap[12]);
    return [width, -(dx + ink[0] - from), dx + ink[2] - from, a.ascent - shift, a.descent + shift, -ink[1] - shift, ink[3] + shift,
      a.ascent - shift, a.descent + shift, a.hanging - shift, -shift, a.ideographic - shift];
  }
  function dictionary(value, what) {
    if (value === undefined || value === null) return {};
    if (typeof value !== 'object' && typeof value !== 'function') throw new TypeErrorC(`${what} is not an object.`);
    return value;
  }
  function enumMember(value, list, type) {
    const v = String(value);
    if (!list.includes(v)) throw new TypeErrorC(`The provided value '${v}' is not a valid enum value of type ${type}.`);
    return v;
  }
  function partsOf(self, kind) {
    const p = clusterParts.get(self);
    if (!p || p.kind !== kind) throw new TypeErrorC('Illegal invocation');
    return p;
  }
  // A cluster of `measureText(text).getTextClusters()`: where it is drawn from, in the alignment
  // and baseline its position is for (x from the left edge of the text, y from its top).
  class TextCluster {
    constructor(token, parts) {
      if (token !== secret) throw illegal();
      clusterParts.set(this, parts);
    }
    get x() { return partsOf(this, 'cluster').x; }
    get y() { return partsOf(this, 'cluster').y; }
    get start() { return partsOf(this, 'cluster').c.start; }
    get end() { return partsOf(this, 'cluster').c.end; }
    get align() { return partsOf(this, 'cluster').align; }
    get baseline() { return partsOf(this, 'cluster').baseline; }
    get font() { return partsOf(this, 'cluster').font; }
  }
  webidl(TextCluster, 'TextCluster');
  // Glyphs of a ShapedText placed by the alignment of the context at shapeText() time; a
  // GlyphCluster is the run of one cluster.
  class GlyphRun {
    constructor(token, parts) {
      if (token !== secret) throw illegal();
      clusterParts.set(this, parts);
    }
    get x() { return partsOf(this, 'glyphs').x; }
    get y() { return 0; }
    get width() { return partsOf(this, 'glyphs').width; }
    textMetrics() {
      const p = partsOf(this, 'glyphs');
      return new TextMetrics(secret, rangeMetrics(p.a, p.list), p.a.snap);
    }
  }
  class GlyphCluster extends GlyphRun {
    get start() { return partsOf(this, 'glyphs').list[0].start; }
    get end() { return partsOf(this, 'glyphs').list[0].end; }
  }
  webidl(GlyphRun, 'GlyphRun');
  webidl(GlyphCluster, 'GlyphCluster');
  function shaped(self) {
    const s = shapedTexts.get(self);
    if (!s) throw new TypeErrorC('Illegal invocation');
    return analysis(s);
  }
  class ShapedText {
    constructor(token, snap) {
      if (token !== secret) throw illegal();
      shapedTexts.set(this, snap);
    }
    get width() { return shaped(this).width; }
    glyphClusters(...args) {
      const a = shaped(this);
      const [start, end] = indexRange(a, args, 'glyphClusters', true);
      return overlapping(a, start, end).map((c) => new GlyphCluster(secret,
        { kind: 'glyphs', a, list: [c], x: a.dx + c.x, width: c.width }));
    }
    glyphRuns() {
      const a = shaped(this);
      const runs = new Map();
      for (const c of a.visual) {
        if (!runs.has(c.run)) runs.set(c.run, []);
        runs.get(c.run).push(c);
      }
      return [...runs.values()].map((list) => new GlyphRun(secret,
        { kind: 'glyphs', a, list, x: a.dx + list[0].x, width: list.reduce((w, c) => w + c.width, 0) }));
    }
    advanceToPosition(x) {
      const a = shaped(this);
      return indexAt(a, finite(x, 'x') - a.dx);
    }
    positionToAdvance(index) {
      const a = shaped(this);
      const i = ulong(index, 'index');
      if (i > a.length) throw domError('IndexSizeError', `Failed to execute 'positionToAdvance': The provided index is out of range.`);
      return a.dx + caretX(a, i);
    }
    actualBoundingBox(...args) {
      const a = shaped(this);
      const [start, end] = indexRange(a, args, 'actualBoundingBox', false);
      return boundingBox(a, start, end);
    }
    selectionRects(...args) { return selectionRects(shaped(this), args, 'selectionRects'); }
  }
  webidl(ShapedText, 'ShapedText');
  function measured(self) {
    const snap = snapshots.get(self);
    if (!snap) throw new TypeErrorC('Illegal invocation');
    return analysis(snap);
  }
  class TextMetrics {
    constructor() {
      const token = arguments[0], values = arguments[1], snap = arguments[2];
      if (token !== secret) throw illegal();
      metrics.set(this, values);
      snapshots.set(this, snap);
    }
    getActualBoundingBox(...args) {
      const a = measured(this);
      const [start, end] = indexRange(a, args, 'getActualBoundingBox', false);
      return boundingBox(a, start, end);
    }
    getSelectionRects(...args) { return selectionRects(measured(this), args, 'getSelectionRects'); }
    getIndexFromOffset(offset) {
      if (arguments.length < 1) throw new TypeErrorC(`Failed to execute 'getIndexFromOffset': 1 argument required, but only 0 present.`);
      const a = measured(this);
      return indexAt(a, finite(offset, 'offset') - a.dx);
    }
    getTextClusters(...args) {
      const a = measured(this);
      let start = 0, end = a.length, options;
      if (args.length <= 1 && (args[0] === undefined || args[0] === null || typeof args[0] === 'object')) options = dictionary(args[0], 'options');
      else {
        [start, end] = indexRange(a, args, 'getTextClusters', true);
        options = dictionary(args[2], 'options');
      }
      const snap = a.snap;
      const align = options.align === undefined ? snap[14] : enumMember(options.align, TEXT_ALIGNS, 'CanvasTextAlign');
      const baseline = options.baseline === undefined ? snap[12] : enumMember(options.baseline, TEXT_BASELINES, 'CanvasTextBaseline');
      const font = options.font === undefined ? snap[13] : String(options.font);
      const y = baselineShift(a, snap[12]) - baselineShift(a, baseline);
      const fraction = alignFraction(snap, align);
      return overlapping(a, start, end).map((c) => new TextCluster(secret,
        { kind: 'cluster', a, c, x: a.dx + c.x + fraction * c.width, y, align, baseline, font }));
    }
  }
  // What fillTextCluster, fillGlyphRun, fillGlyphRuns and their stroke forms draw (canvas.rs
  // `draw_text_parts`), each part [snapshot, visual indexes of its clusters, the x of the start of
  // the line and the y of its alphabetic baseline, maxWidth or 0]; null draws nothing.
  function drawParts(kind, args) {
    const x = +args[1], y = +args[2];
    if (!isFinite(x) || !isFinite(y)) return null;
    if (kind === 'cluster') {
      const p = partsOf(args[0], 'cluster');
      const o = dictionary(args[3], 'options');
      const align = o.align === undefined ? p.align : enumMember(o.align, TEXT_ALIGNS, 'CanvasTextAlign');
      const baseline = o.baseline === undefined ? p.baseline : enumMember(o.baseline, TEXT_BASELINES, 'CanvasTextBaseline');
      const xe = o.x === undefined ? p.x : +o.x;
      const ye = o.y === undefined ? p.y : +o.y;
      const max = o.maxWidth === undefined ? 0 : +o.maxWidth;
      if (!isFinite(xe) || !isFinite(ye) || (o.maxWidth !== undefined && !(max > 0 && isFinite(max)))) return null;
      const a = p.a;
      return [[a.snap, [p.c.vi], x + xe - alignFraction(a.snap, align) * p.c.width - p.c.x, y + ye + baselineShift(a, baseline), max]];
    }
    let list = [args[0]];
    if (kind === 'runs') {
      if (args[0] === null || args[0] === undefined || typeof args[0][Symbol.iterator] !== 'function') {
        throw new TypeErrorC('The provided value cannot be converted to a sequence.');
      }
      list = [...args[0]];
    }
    return list.map((run) => {
      const p = partsOf(run, 'glyphs');
      return [p.a.snap, p.list.map((c) => c.vi), x + p.a.dx, y + baselineShift(p.a, p.a.snap[12]), 0];
    });
  }
  METRICS.forEach((name, index) => {
    defineProperty(TextMetrics.prototype, name, {
      get() {
        const values = metrics.get(this);
        if (!values) throw new TypeErrorC('Illegal invocation');
        return values[index];
      },
      enumerable: true, configurable: true,
    });
  });
  webidl(TextMetrics, 'TextMetrics');


  // ---- CanvasFilter -----------------------------------------------------
  // `new CanvasFilter(init)`: filter primitives as dictionaries (a dictionary or a sequence of
  // them, applied in order), checked as Chrome does and kept as the SVG <filter> that draws
  // them: canvas.rs renders a draw through it as it does through `url(#id)` (`filterMarkup`).
  // The primitives work in sRGB, as a canvas filter does.
  const filters = new WeakMap();
  const FILTER_ID = 'pyro-canvas-filter';
  const hasOwn = Object.prototype.hasOwnProperty;
  const ArrayFrom = Array.from;
  const StringC = String;
  function isObject(v) { return v !== null && (typeof v === 'object' || typeof v === 'function'); }
  function isSequence(v) { return isObject(v) && typeof v[Symbol.iterator] === 'function'; }
  function nonNegative(n) { return n < 0 ? 0 : n; }
  function filterAttr(v) { return StringC(v).replace(/&/g, '&amp;').replace(/"/g, '&quot;').replace(/</g, '&lt;'); }
  // A `double` member: the value must convert to a finite number.
  function filterDouble(v, what) {
    const n = +v;
    if (!isFinite(n)) throw new TypeErrorC(`The provided value for '${what}' is not a finite number.`);
    return n;
  }
  // A member that may be left out (`fallback`); one that is present, even as undefined, must be valid.
  function filterNumber(dict, key, fallback) {
    return key in dict ? filterDouble(dict[key], key) : fallback;
  }
  // sequence<double>.
  function filterSequence(v, what) {
    if (!isSequence(v)) throw new TypeErrorC(`The provided value for '${what}' is not a sequence.`);
    return ArrayFrom(v, (x) => filterDouble(x, what));
  }
  // (double or sequence<double>): an iterable object is a sequence of at most two numbers, any
  // other value is one number.
  function filterNumbers(v, what) {
    if (!isSequence(v)) return [filterDouble(v, what)];
    const list = filterSequence(v, what);
    if (list.length > 2) throw new TypeErrorC(`The provided value for '${what}' has more than two numbers.`);
    return list.length ? list : [0];
  }
  function filterEnum(dict, key, values, fallback) {
    if (!(key in dict)) return fallback;
    const value = StringC(dict[key]);
    if (!values.includes(value)) throw new TypeErrorC(`The provided value '${value}' is not a valid enum value for '${key}'.`);
    return value;
  }
  const NO_EFFECT = '<feOffset dx="0" dy="0"/>';
  // Each primitive of a CanvasFilter: its dictionary to the markup of the SVG primitive.
  const PRIMITIVES = {
    gaussianBlur(o) {
      if (!('stdDeviation' in o)) throw new TypeErrorC("A gaussianBlur filter needs a 'stdDeviation'.");
      const [x, y = x] = filterNumbers(o.stdDeviation, 'stdDeviation');
      return `<feGaussianBlur stdDeviation="${nonNegative(x)} ${nonNegative(y)}"/>`;
    },
    dropShadow(o) {
      const dx = filterNumber(o, 'dx', 2);
      const dy = filterNumber(o, 'dy', 2);
      const [sx, sy = sx] = 'stdDeviation' in o ? filterNumbers(o.stdDeviation, 'stdDeviation') : [2];
      const opacity = filterNumber(o, 'floodOpacity', 1);
      let color = 'black';
      if ('floodColor' in o) {
        const given = o.floodColor;
        const parsed = typeof given === 'string' ? parseColor(given) : null;
        if (parsed === null) throw new TypeErrorC(`The provided value for 'floodColor' is not a color.`);
        color = parsed;
      }
      return `<feDropShadow dx="${dx}" dy="${dy}" stdDeviation="${nonNegative(sx)} ${nonNegative(sy)}" flood-color="${filterAttr(color)}" flood-opacity="${opacity < 0 ? 0 : opacity > 1 ? 1 : opacity}"/>`;
    },
    colorMatrix(o) {
      const type = filterEnum(o, 'type', ['matrix', 'saturate', 'hueRotate', 'luminanceToAlpha'], 'matrix');
      if (type === 'luminanceToAlpha') return '<feColorMatrix type="luminanceToAlpha"/>';
      if (type === 'matrix') {
        if (!('values' in o)) throw new TypeErrorC("A colorMatrix filter of type 'matrix' needs 'values'.");
        const values = filterSequence(o.values, 'values');
        if (values.length !== 20) throw new TypeErrorC("The 'values' of a colorMatrix filter of type 'matrix' must have 20 numbers.");
        return `<feColorMatrix type="matrix" values="${values.join(' ')}"/>`;
      }
      const value = filterNumber(o, 'values', type === 'saturate' ? 1 : 0);
      return `<feColorMatrix type="${type}" values="${type === 'saturate' ? nonNegative(value) : value}"/>`;
    },
    componentTransfer(o) {
      let out = '';
      for (const member of ['funcR', 'funcG', 'funcB', 'funcA']) {
        const f = o[member];
        if (f === undefined) continue;
        if (!isObject(f)) throw new TypeErrorC(`The provided value for '${member}' is not a dictionary.`);
        let type = filterEnum(f, 'type', ['identity', 'table', 'discrete', 'linear', 'gamma'], 'identity');
        let attrs = '';
        if ('tableValues' in f) {
          const table = filterSequence(f.tableValues, 'tableValues');
          // One entry is the constant it names (Skia's table), which the SVG table of a single
          // value (no interval to interpolate in) does not give: the same value twice does.
          if (table.length === 1) table.push(table[0]);
          // An empty table is the identity (SVG feFunc).
          if (table.length) attrs += ` tableValues="${table.join(' ')}"`;
          else if (type === 'table' || type === 'discrete') type = 'identity';
        } else if (type === 'table' || type === 'discrete') {
          type = 'identity';
        }
        for (const key of ['slope', 'intercept', 'amplitude', 'exponent', 'offset']) {
          if (key in f) attrs += ` ${key}="${filterDouble(f[key], key)}"`;
        }
        out += `<feFunc${member.slice(4)} type="${type}"${attrs}/>`;
      }
      return `<feComponentTransfer>${out}</feComponentTransfer>`;
    },
    convolveMatrix(o) {
      if (!('kernelMatrix' in o)) throw new TypeErrorC("A convolveMatrix filter needs a 'kernelMatrix'.");
      if (!isSequence(o.kernelMatrix)) throw new TypeErrorC("The 'kernelMatrix' is not a sequence.");
      const rows = ArrayFrom(o.kernelMatrix, (row) => filterSequence(row, 'kernelMatrix'));
      const height = rows.length;
      const width = height ? rows[0].length : 0;
      if (height === 0 || (width === 0 && height > 1) || rows.some((row) => row.length !== width)) {
        throw new TypeErrorC("The 'kernelMatrix' must be a non-empty, rectangular matrix.");
      }
      const divisor = filterNumber(o, 'divisor', undefined);
      if (divisor === 0) throw new TypeErrorC("The 'divisor' of a convolveMatrix filter cannot be 0.");
      const bias = filterNumber(o, 'bias', 0);
      const target = (key, size) => {
        if (!(key in o)) return MathC.floor(size / 2);
        const n = MathC.trunc(filterDouble(o[key], key));
        if (n < 0 || n >= size) throw new TypeErrorC(`The '${key}' of a convolveMatrix filter is outside its kernel.`);
        return n;
      };
      const targetX = target('targetX', width);
      const targetY = target('targetY', height);
      const edgeMode = filterEnum(o, 'edgeMode', ['duplicate', 'wrap', 'none'], 'duplicate');
      const preserveAlpha = 'preserveAlpha' in o ? !!o.preserveAlpha : false;
      // A kernel without cells changes nothing.
      if (width === 0) return NO_EFFECT;
      return `<feConvolveMatrix order="${width} ${height}" kernelMatrix="${rows.flat().join(' ')}"${divisor === undefined ? '' : ` divisor="${divisor}"`} bias="${bias}" targetX="${targetX}" targetY="${targetY}" edgeMode="${edgeMode}" preserveAlpha="${preserveAlpha}"/>`;
    },
    turbulence(o) {
      const [fx, fy = fx] = 'baseFrequency' in o ? filterNumbers(o.baseFrequency, 'baseFrequency') : [0];
      if (fx < 0 || fy < 0) throw new TypeErrorC("The 'baseFrequency' of a turbulence filter cannot be negative.");
      let octaves = 1;
      if ('numOctaves' in o) {
        octaves = filterDouble(o.numOctaves, 'numOctaves');
        if (octaves < 0) throw new TypeErrorC("The 'numOctaves' of a turbulence filter cannot be negative.");
        // Octaves past the 24th add less than one 8-bit step.
        octaves = MathC.min(MathC.trunc(octaves), 24);
      }
      const seed = filterNumber(o, 'seed', 0);
      const stitch = filterEnum(o, 'stitchTiles', ['stitch', 'noStitch'], 'noStitch');
      const type = filterEnum(o, 'type', ['fractalNoise', 'turbulence'], 'turbulence');
      return `<feTurbulence color-interpolation-filters="linearRGB" baseFrequency="${fx} ${fy}" numOctaves="${octaves}" seed="${seed}" stitchTiles="${stitch}" type="${type}"/>`;
    },
  };
  // The primitives of `init` (a dictionary or a sequence of them) as SVG markup. A dictionary
  // naming no filter is an error for `new CanvasFilter` and, `lenient` (the `filter` option of
  // beginLayer, which also takes a CSS string), left out, so that the option names no filter.
  function filterPrimitives(init, lenient) {
    let markup = '';
    for (const item of isSequence(init) ? ArrayFrom(init) : [init]) {
      const name = isObject(item) && 'name' in item ? item.name : undefined;
      if (typeof name !== 'string' || !hasOwn.call(PRIMITIVES, name)) {
        if (lenient) return null;
        throw new TypeErrorC(isObject(item) ? 'A filter needs the name of a known filter.' : 'A filter must be a dictionary.');
      }
      markup += PRIMITIVES[name](item);
    }
    return markup;
  }
  // The filter region is the canvas (the bounding box of the picture it filters): what a primitive
  // moves or spreads past the canvas could not show.
  function filterElement(primitives) {
    return `<filter id="${FILTER_ID}" x="-100%" y="-100%" width="300%" height="300%" color-interpolation-filters="sRGB">${primitives || NO_EFFECT}</filter>`;
  }
  class CanvasFilter {
    constructor(init = []) {
      filters.set(this, filterElement(filterPrimitives(init, false)));
    }
  }
  webidl(CanvasFilter, 'CanvasFilter');

  return {
    DOMRectList, DOMRectReadOnly, DOMRect, SVGRect: DOMRect, DOMQuad, DOMPointReadOnly, DOMPoint, SVGPoint: DOMPoint, DOMMatrixReadOnly, DOMMatrix, SVGMatrix: DOMMatrix, WebKitCSSMatrix: DOMMatrix,
    geometryParts(value) {
      const mutable = mutableGeometry.has(value);
      const p = pointState.get(value);
      if (p) return [mutable ? 'DOMPoint' : 'DOMPointReadOnly', [p.x, p.y, p.z, p.w]];
      const rect = rectParts(value);
      if (rect) return [isMutableRect(value) ? 'DOMRect' : 'DOMRectReadOnly', rect];
      const points = quadPoints(value);
      if (points) return ['DOMQuad', [points[0], points[1], points[2], points[3]]];
      const matrix = matrixState.get(value);
      if (!matrix) return undefined;
      const m = matrix.m;
      return [mutable ? 'DOMMatrix' : 'DOMMatrixReadOnly', matrix.is2D ? [m[0], m[1], m[4], m[5], m[12], m[13]] : m.slice()];
    },
    geometryFromParts(name, v) {
      switch (name) {
        case 'DOMPoint': return new DOMPoint(v[0], v[1], v[2], v[3]);
        case 'DOMPointReadOnly': return new DOMPointReadOnly(v[0], v[1], v[2], v[3]);
        case 'DOMRect': return new DOMRect(v[0], v[1], v[2], v[3]);
        case 'DOMRectReadOnly': return new DOMRectReadOnly(v[0], v[1], v[2], v[3]);
        case 'DOMQuad': return quadFromPoints(v);
        case 'DOMMatrix': case 'DOMMatrixReadOnly':
          return make(name === 'DOMMatrix' ? DOMMatrix : DOMMatrixReadOnly,
            v.length === 6 ? from2D(v[0],v[1],v[2],v[3],v[4],v[5]) : v, v.length === 6);
        default: throw domError('DataCloneError', 'Unknown geometry value');
      }
    },
    rectList(rects) { return new DOMRectList(secret, rects); },
    svgRectValue(x,y,width,height) { return new SvgRectValue(x,y,width,height); },
    viewBoxRect,
    rectValue(x,y,width,height,readonly) { return readonly ? new DOMRectReadOnly(x,y,width,height) : new DOMRect(x,y,width,height); },
    Path2D, ImageData, CanvasGradient, CanvasPattern, TextMetrics, CanvasFilter,
    ImageBitmap, ImageBitmapRenderingContext, OffscreenCanvas, createImageBitmap,
    // Helpers for canvas.rs.
    // A <canvas>'s bitmaprenderer context, and what one shows ([handle, width, height] or null).
    bitmapRenderer(canvas) { return new ImageBitmapRenderingContext(secret, canvas); },
    rendererImage,
    gradient(kind, args) { return new CanvasGradient(secret, kind, args); },
    pattern(repetition, image) { return new CanvasPattern(secret, repetition, image); },
    textMetrics(values, snap) { return new TextMetrics(secret, values, snap); },
    shapedText(snap) { return new ShapedText(secret, snap); },
    drawParts,
    imageData(width, height, settings) { return new ImageData(width, height, settings); },
    // createImageData: ImageDataSettings with the context's color space as
    // the default; the 8-bit copy of an ImageData's data (putImageData);
    // the pixel format check of getImageData's settings.
    imageDataIn(width, height, settings, space) {
      const o = dict(settings);
      const colorSpace = o.colorSpace;
      const pixelFormat = o.pixelFormat;
      return new ImageData(width, height, { colorSpace: colorSpace === undefined ? space : colorSpace, pixelFormat });
    },
    unorm8Of,
    pixelFormatOf(settings) {
      const raw = dict(settings).pixelFormat;
      const format = raw === undefined ? 'rgba-unorm8' : `${raw}`;
      if (!PIXEL_FORMATS.includes(format)) throw new TypeErrorC(`The provided value '${format}' is not a valid enum value of type ImageDataPixelFormat.`);
      if (format === 'rgba-float16' && !Float16ArrayC) throw new TypeErrorC('Float16Array is not supported.');
      return format;
    },
    // An ImageData over `data` (a Uint8ClampedArray the native side filled).
    // `format` 'rgba-float16' turns 8-bit data into floats; the pixel format
    // otherwise follows the data's type (a cloned float ImageData).
    imageDataOf(data, width, height, space, format) {
      if (format === 'rgba-float16' && !isFloat16(data)) {
        data = data instanceof Float32Array ? new Float16ArrayC(data) : float16Of(data);
      }
      const o = Object.create(ImageData.prototype);
      images.set(o, { width, height, data, colorSpace: space, pixelFormat: isFloat16(data) ? 'rgba-float16' : 'rgba-unorm8' });
      return o;
    },
    // Structured serialization and transfer (canvas.rs `canvas_object_of`):
    // [0, handle] for an ImageBitmap, [1, width, height, placeholder] for an
    // OffscreenCanvas that may be transferred (`transfer`), undefined for
    // anything else; DataCloneError for a detached source or an
    // OffscreenCanvas with a context.
    describeTransferable(value, transfer) {
      const b = bitmaps.get(value);
      if (b) {
        if (!b.image) throw domError('DataCloneError', 'An ImageBitmap is detached and could not be cloned.');
        return [0, b.image];
      }
      const o = offscreens.get(value);
      if (!o || !transfer) return undefined;
      if (o.detached) throw domError('DataCloneError', 'An OffscreenCanvas is detached and could not be transferred.');
      if (o.context || o.renderer || o.webgl) throw domError('InvalidStateError', 'An OffscreenCanvas could not be transferred because it had a rendering context.');
      return [1, o.width, o.height, o.placeholder, o.lang, o.rtl];
    },
    // A transferred ImageBitmap or OffscreenCanvas: detached here.
    detachTransferable(value) {
      const b = bitmaps.get(value);
      if (b) { b.image = null; return true; }
      const o = offscreens.get(value);
      if (!o) return false;
      o.detached = true;
      o.width = 0;
      o.height = 0;
      o.placeholder = null;
      return true;
    },
    // The ImageBitmap of `made` ([handle, width, height]).
    bitmapOf(made) { return newBitmap(made); },
    // An OffscreenCanvas showing on `placeholder` (a native handle or null).
    offscreenOf(width, height, placeholder, lang, rtl) {
      const canvas = new OffscreenCanvas(width, height);
      oc(canvas).placeholder = placeholder;
      if (lang !== undefined) oc(canvas).lang = lang;
      if (rtl !== undefined) oc(canvas).rtl = Boolean(rtl);
      return canvas;
    },
    // [width, height, data, colorSpace] of an ImageData, or null.
    imageInfo(value) { const s = images.get(value); return s ? [s.width, s.height, s.data, s.colorSpace, s.pixelFormat] : null; },
    // The gradient or pattern record of a fill/stroke style.
    paintRecord(value) { return gradients.get(value) || patterns.get(value) || null; },
    frameCanvasSource(image) { return bitmaps.has(image) || offscreens.has(image); },
    sourceOf,
    contextSettings,
    // [a, b, c, d, e, f] of a DOMMatrix2DInit (validated), for setTransform.
    matrix2D(init) {
      const m = matrixState.has(init) ? matrixState.get(init).m : fixup(init, true).m;
      return [m[0], m[1], m[4], m[5], m[12], m[13]];
    },
    matrix(a, b, c, d, e, f) { return make(DOMMatrix, from2D(a, b, c, d, e, f), true); },
    // The <filter> markup of a CanvasFilter (`ctx.filter = value`), or null for any other value.
    filterMarkup(value) { const markup = filters.get(value); return markup === undefined ? null : markup; },
    // The `filter` of beginLayer's options: undefined without one, else `[0, css]` for a value
    // taken as a CSS filter, `[1, markup]` for a CanvasFilter or filter dictionaries. Throws a
    // TypeError for options that are not a dictionary and for an invalid filter dictionary.
    layerFilter(options) {
      if (options !== undefined && options !== null && !isObject(options)) {
        throw new TypeErrorC("The provided value is not of type 'CanvasLayerOptions'.");
      }
      const value = options === undefined || options === null ? undefined : options.filter;
      if (value === undefined) return undefined;
      if (isObject(value)) {
        const made = filters.get(value);
        if (made !== undefined) return [1, made];
        const primitives = filterPrimitives(value, true);
        if (primitives) {
          // A lone isotropic gaussianBlur is equivalent to CSS blur() and shares its exact blur path.
          const blur = /^<feGaussianBlur stdDeviation="([^ ]+) \1"\/>$/.exec(primitives);
          if (blur) return [0, `blur(${blur[1]}px)`];
          return [1, filterElement(primitives)];
        }
        // (DOMString or CanvasFilter): any other object is its string.
      }
      return [0, StringC(value)];
    },
    pathOps(value) { return paths.get(value) || null; },
    isFillStyle(value) { return gradients.has(value) || patterns.has(value); },
    imageSize(value) { const s = images.get(value); return s ? [s.width, s.height, s.colorSpace, s.pixelFormat] : null; },
    roundRectRadii,
  };
})
