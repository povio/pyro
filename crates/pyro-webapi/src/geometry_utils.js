(native => {
  'use strict';
  // CSSOM View GeometryUtils (https://drafts.csswg.org/cssom-view/#the-geometryutils-interface).
  // `native.info(node, other)` is a GeometryNode's boxes in the client coordinates of the
  // document that holds it and `other` (null: it has no box); the rest is arithmetic.
  const BOXES = ['margin', 'border', 'padding', 'content'];
  const TypeErrorC = TypeError, NumberC = Number, StringC = String, hypot = Math.hypot;

  // A 2D affine map [a, b, c, d, e, f]: (x, y) -> (a x + c y + e, b x + d y + f).
  const apply = (m, x, y) => [m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]];
  const mul = (m, n) => [
    m[0] * n[0] + m[2] * n[1], m[1] * n[0] + m[3] * n[1],
    m[0] * n[2] + m[2] * n[3], m[1] * n[2] + m[3] * n[3],
    m[0] * n[4] + m[2] * n[5] + m[4], m[1] * n[4] + m[3] * n[5] + m[5]];
  function invert(m) {
    const det = m[0] * m[3] - m[1] * m[2];
    if (!det || !isFinite(det)) return null;
    const a = m[3] / det, b = -m[1] / det, c = -m[2] / det, d = m[0] / det;
    return [a, b, c, d, -(a * m[4] + c * m[5]), -(b * m[4] + d * m[5])];
  }

  function dictionary(value, type) {
    if (value === undefined || value === null) return {};
    if (typeof value !== 'object' && typeof value !== 'function')
      throw new TypeErrorC(`The provided value is not of type '${type}'.`);
    return value;
  }
  function boxType(value, member) {
    if (value === undefined) return 'border';
    const text = StringC(value);
    if (!BOXES.includes(text))
      throw new TypeErrorC(`Failed to read the '${member}' property: The provided value '${text}' is not a valid enum value of type CSSBoxType.`);
    return text;
  }
  // DOMPointInit: `x`, `y`, `z` default to 0 and `w` to 1.
  function point(init) {
    const source = dictionary(init, 'DOMPointInit');
    const member = (name, fallback) => source[name] === undefined ? fallback : NumberC(source[name]);
    const w = member('w', 1), x = member('x', 0), y = member('y', 0), z = member('z', 0);
    return {x, y, z, w};
  }
  // DOMQuadInit: `p1`..`p4` are DOMPointInits.
  function quadPoints(init) {
    const source = dictionary(init, 'DOMQuadInit');
    return [source.p1, source.p2, source.p3, source.p4].map(point);
  }

  // `node`'s boxes where `other` is (see the native), or null.
  const geometry = (node, other) => native.info(node, other);

  // Fragment `index` of `info` as {x, y, a, b, w, h}: its top-left corner, the viewport vectors
  // of one unit along its own two axes, and its untransformed size. A box of one fragment has
  // the size layout gives it, so a scaled box is told from a bigger one.
  function fragmentBasis(info, index) {
    const q = info.quads[index];
    let w = hypot(q[2] - q[0], q[3] - q[1]), h = hypot(q[6] - q[0], q[7] - q[1]);
    if (info.quads.length === 1 && info.w > 0 && info.h > 0) { w = info.w; h = info.h; }
    const unit = (x, y, length, fallback) => length > 0 ? [x / length, y / length] : fallback;
    let a = unit(q[2] - q[0], q[3] - q[1], w, [1, 0]), b = unit(q[6] - q[0], q[7] - q[1], h, [0, 1]);
    // An untransformed box is exactly axis-aligned (no rounding noise in its edges).
    const near = (v, e) => v > e - 1e-9 && v < e + 1e-9;
    if (near(a[0], 1) && near(a[1], 0) && near(b[0], 0) && near(b[1], 1)) { a = [1, 0]; b = [0, 1]; }
    return {x: q[0], y: q[1], a, b, w, h};
  }

  // The rect of box `name` of fragment `index`, in the fragment's own border-box space. An inline
  // box's start edges belong to its first fragment and its end edges to its last.
  function localRect(info, name, index, w, h) {
    const first = !info.inline || index === 0, last = !info.inline || index === info.quads.length - 1;
    const [bt, br, bb, bl] = info.border, [pt, pr, pb, pl] = info.padding, [mt, mr, mb, ml] = info.margin;
    let x0 = 0, y0 = 0, x1 = w, y1 = h;
    if (name === 'margin') {
      if (first) x0 -= ml;
      if (last) x1 += mr;
      y0 -= mt; y1 += mb;
    } else if (name !== 'border') {
      if (first) x0 += bl;
      if (last) x1 -= br;
      y0 += bt; y1 -= bb;
      if (name === 'content') {
        if (first) x0 += pl;
        if (last) x1 -= pr;
        y0 += pt; y1 -= pb;
      }
    }
    return [x0, y0, x1, y1];
  }

  // The map from the coordinates of `info`'s box `name` (of its first fragment) to the space
  // its quads are in.
  function boxMatrix(info, name) {
    const f = fragmentBasis(info, 0);
    const [x0, y0] = localRect(info, name, 0, f.w, f.h);
    return [f.a[0], f.a[1], f.b[0], f.b[1], f.x + x0 * f.a[0] + y0 * f.b[0], f.y + x0 * f.a[1] + y0 * f.b[1]];
  }

  function newQuad(points) {
    const [p1, p2, p3, p4] = points.map(([x, y]) => ({x, y}));
    return new DOMQuad(p1, p2, p3, p4);
  }

  function getBoxQuads(self, opts) {
    opts = dictionary(opts, 'BoxQuadOptions');
    const box = boxType(opts.box, 'box');
    const relativeTo = opts.relativeTo;
    const info = geometry(self, relativeTo);
    let into = null, flat = false;
    if (relativeTo !== undefined) {
      // The space of the other node's border box: its top-left corner is the origin.
      const target = geometry(relativeTo, self);
      if (info === null || target === null) return [];
      into = invert(boxMatrix(target, 'border'));
      // A target that is flattened (scale(0)) has no inverse: every coordinate is NaN.
      flat = into === null;
    }
    if (info === null) return [];
    const map = (x, y) => flat ? [NaN, NaN] : into === null ? [x, y] : apply(into, x, y);
    const result = [];
    for (let i = 0; i < info.quads.length; i++) {
      const q = info.quads[i];
      if (box === 'border') {
        // The quad as layout has it.
        result.push(newQuad([map(q[0], q[1]), map(q[2], q[3]), map(q[4], q[5]), map(q[6], q[7])]));
        continue;
      }
      const f = fragmentBasis(info, i);
      const [x0, y0, x1, y1] = localRect(info, box, i, f.w, f.h);
      const corner = (x, y) => map(f.x + x * f.a[0] + y * f.b[0], f.y + x * f.a[1] + y * f.b[1]);
      result.push(newQuad([corner(x0, y0), corner(x1, y0), corner(x1, y1), corner(x0, y1)]));
    }
    return result;
  }

  // The map from `from`'s `fromBox` space to `self`'s `toBox` space; NotFoundError for a node
  // without a box.
  function conversion(self, from, opts) {
    opts = dictionary(opts, 'ConvertCoordinateOptions');
    const fromBox = boxType(opts.fromBox, 'fromBox'), toBox = boxType(opts.toBox, 'toBox');
    const source = geometry(from, self), target = geometry(self, from);
    if (source === null || target === null)
      throw new DOMException('The node has no box to convert coordinates of.', 'NotFoundError');
    const back = invert(boxMatrix(target, toBox));
    // A target that is flattened (scale(0)) has no inverse: every coordinate is NaN.
    return back === null ? [NaN, NaN, NaN, NaN, NaN, NaN] : mul(back, boxMatrix(source, fromBox));
  }

  function convertPointFromNode(self, init, from, opts) {
    const p = point(init);
    opts = dictionary(opts, 'ConvertCoordinateOptions');
    const fromBox = boxType(opts.fromBox, 'fromBox'), toBox = boxType(opts.toBox, 'toBox');
    const source = geometry(from, self), target = geometry(self, from);
    const isPseudo = o => o != null && typeof o === 'object' && !('nodeType' in o);
    if ((source === null && isPseudo(from)) || (target === null && isPseudo(self)))
      return null;
    if (source === null || target === null)
      throw new DOMException('The node has no box to convert coordinates of.', 'NotFoundError');
    const back = invert(boxMatrix(target, toBox));
    const m = back === null ? [NaN, NaN, NaN, NaN, NaN, NaN] : mul(back, boxMatrix(source, fromBox));
    const [x, y] = apply(m, p.x, p.y);
    return new DOMPoint(x, y, p.z, p.w);
  }
  function convertQuadFromNode(self, init, from, opts) {
    const points = quadPoints(init);
    const m = conversion(self, from, opts);
    return newQuad(points.map(p => apply(m, p.x, p.y)));
  }
  function convertRectFromNode(self, rect, from, opts) {
    if (rect === null || typeof rect !== 'object' && typeof rect !== 'function')
      throw new TypeErrorC('Failed to execute \'convertRectFromNode\': parameter 1 is not of type \'DOMRectReadOnly\'.');
    const x = NumberC(rect.x), y = NumberC(rect.y), w = NumberC(rect.width), h = NumberC(rect.height);
    const m = conversion(self, from, opts);
    return newQuad([[x, y], [x + w, y], [x + w, y + h], [x, y + h]].map(([px, py]) => apply(m, px, py)));
  }

  return {getBoxQuads, convertPointFromNode, convertQuadFromNode, convertRectFromNode};
})
