// WebXR Device API + WebXR Modules + WebXR Test API + lightweight WebGL1/WebGL2 context.
// Loaded lazily by webxr.rs per realm.
((native) => {
  'use strict';

  const O = Object;
  const MathC = Math;
  const PromiseC = Promise;
  const TypeErrorC = TypeError;
  const RangeErrorC = RangeError;
  const EventC = Event;
  const EventTargetC = EventTarget;
  const Float32ArrayC = Float32Array;
  const DOMPointReadOnlyC = DOMPointReadOnly;
  const SetC = Set;
  const MapC = Map;
  const WeakMapC = WeakMap;

  const dom = (msg, name) => new DOMException(msg, name);
  const illegal = (name) => new TypeErrorC(`Illegal constructor: ${name}`);
  const slot = (map, self) => {
    const st = map.get(self);
    if (!st) throw new TypeErrorC('Illegal invocation');
    return st;
  };
  const idl = (ctor, name, zeroLen = false) => {
    O.defineProperty(ctor.prototype, Symbol.toStringTag, { value: name, configurable: true });
    if (zeroLen) O.defineProperty(ctor, 'length', { value: 0, configurable: true });
    for (const k of O.getOwnPropertyNames(ctor.prototype)) {
      if (k === 'constructor') continue;
      const d = O.getOwnPropertyDescriptor(ctor.prototype, k);
      if (d && d.configurable && !d.enumerable) {
        d.enumerable = true;
        O.defineProperty(ctor.prototype, k, d);
      }
    }
  };
  const handler = (ctor, name, getMap) => {
    const prop = 'on' + name;
    const getter = function() {
      const st = getMap(this, prop);
      return st.handlers ? (st.handlers[name] || null) : null;
    };
    const setter = function(v) {
      const st = getMap(this, prop);
      if (!st.handlers) st.handlers = O.create(null);
      const prev = st.handlers[name];
      if (prev) this.removeEventListener(name, prev);
      const fn = typeof v === 'function' ? v : null;
      st.handlers[name] = fn;
      if (fn) this.addEventListener(name, fn);
    };
    O.defineProperty(getter, 'name', { value: 'get ' + prop, configurable: true });
    O.defineProperty(setter, 'name', { value: 'set ' + prop, configurable: true });
    O.defineProperty(ctor.prototype, prop, { configurable: true, enumerable: true, get: getter, set: setter });
  };
  const ownTag = (self, target) => {
    const tag = target && target.prototype && target.prototype[Symbol.toStringTag];
    if (tag) O.defineProperty(self, Symbol.toStringTag, { value: tag, configurable: true });
  };
  const task = (fn) => setTimeout(fn, 0);
  const fire = (target, ev) => { try { target.dispatchEvent(ev); } catch (_) {} };
  const token = Symbol('xr');

  // ---- 4x4 Column-Major Matrix & Quaternion Math ----------------------------------------------
  const matIdentity = () => new Float32ArrayC([1,0,0,0, 0,1,0,0, 0,0,1,0, 0,0,0,1]);
  const matMul = (a, b) => {
    const out = new Float32ArrayC(16);
    for (let c = 0; c < 4; c++) {
      const c4 = c * 4;
      const b0 = b[c4], b1 = b[c4 + 1], b2 = b[c4 + 2], b3 = b[c4 + 3];
      out[c4]     = a[0]*b0 + a[4]*b1 + a[8]*b2  + a[12]*b3;
      out[c4 + 1] = a[1]*b0 + a[5]*b1 + a[9]*b2  + a[13]*b3;
      out[c4 + 2] = a[2]*b0 + a[6]*b1 + a[10]*b2 + a[14]*b3;
      out[c4 + 3] = a[3]*b0 + a[7]*b1 + a[11]*b2 + a[15]*b3;
    }
    return out;
  };
  const matFromPosQuat = (px, py, pz, qx, qy, qz, qw) => {
    const x2 = qx + qx, y2 = qy + qy, z2 = qz + qz;
    const xx = qx * x2, xy = qx * y2, xz = qx * z2;
    const yy = qy * y2, yz = qy * z2, zz = qz * z2;
    const wx = qw * x2, wy = qw * y2, wz = qw * z2;
    return new Float32ArrayC([
      1 - (yy + zz), xy + wz, xz - wy, 0,
      xy - wz, 1 - (xx + zz), yz + wx, 0,
      xz + wy, yz - wx, 1 - (xx + yy), 0,
      px, py, pz, 1,
    ]);
  };
  const quatFromMat = (m) => {
    const m00 = m[0], m11 = m[5], m22 = m[10];
    const trace = m00 + m11 + m22;
    let x, y, z, w;
    if (trace > 0) {
      const s = 0.5 / MathC.sqrt(trace + 1.0);
      w = 0.25 / s;
      x = (m[6] - m[9]) * s;
      y = (m[8] - m[2]) * s;
      z = (m[1] - m[4]) * s;
    } else if (m00 > m11 && m00 > m22) {
      const s = 2.0 * MathC.sqrt(1.0 + m00 - m11 - m22);
      w = (m[6] - m[9]) / s;
      x = 0.25 * s;
      y = (m[4] + m[1]) / s;
      z = (m[8] + m[2]) / s;
    } else if (m11 > m22) {
      const s = 2.0 * MathC.sqrt(1.0 + m11 - m00 - m22);
      w = (m[8] - m[2]) / s;
      x = (m[4] + m[1]) / s;
      y = 0.25 * s;
      z = (m[9] + m[6]) / s;
    } else {
      const s = 2.0 * MathC.sqrt(1.0 + m22 - m00 - m11);
      w = (m[1] - m[4]) / s;
      x = (m[8] + m[2]) / s;
      y = (m[9] + m[6]) / s;
      z = 0.25 * s;
    }
    const len = MathC.hypot(x, y, z, w) || 1;
    return [x / len, y / len, z / len, w / len];
  };
  const matInvRigid = (m) => {
    const tx = m[12], ty = m[13], tz = m[14];
    const out = new Float32ArrayC(16);
    out[0] = m[0]; out[1] = m[4]; out[2] = m[8];  out[3] = 0;
    out[4] = m[1]; out[5] = m[5]; out[6] = m[9];  out[7] = 0;
    out[8] = m[2]; out[9] = m[6]; out[10] = m[10]; out[11] = 0;
    out[12] = -(out[0]*tx + out[4]*ty + out[8]*tz);
    out[13] = -(out[1]*tx + out[5]*ty + out[9]*tz);
    out[14] = -(out[2]*tx + out[6]*ty + out[10]*tz);
    out[15] = 1;
    return out;
  };
  const matFromFakeTransform = (t) => {
    if (!t) return matIdentity();
    if (t.matrix && t.matrix.length === 16) return new Float32ArrayC(t.matrix);
    const p = t.position || [0, 0, 0];
    const q = t.orientation || [0, 0, 0, 1];
    const len = MathC.hypot(q[0], q[1], q[2], q[3]) || 1;
    return matFromPosQuat(p[0], p[1], p[2], q[0]/len, q[1]/len, q[2]/len, q[3]/len);
  };
  const perspectiveFromFov = (fov, near, far) => {
    const D2R = MathC.PI / 180;
    const upTan = MathC.tan((fov.upDegrees || 45) * D2R);
    const downTan = MathC.tan((fov.downDegrees || 45) * D2R);
    const leftTan = MathC.tan((fov.leftDegrees || 45) * D2R);
    const rightTan = MathC.tan((fov.rightDegrees || 45) * D2R);
    const xScale = 2.0 / (leftTan + rightTan);
    const yScale = 2.0 / (upTan + downTan);
    const out = new Float32ArrayC(16);
    out[0] = xScale;
    out[5] = yScale;
    out[8] = -((leftTan - rightTan) * xScale * 0.5);
    out[9] = ((upTan - downTan) * yScale * 0.5);
    out[11] = -1.0;
    if (far === Infinity) {
      out[10] = -1.0;
      out[14] = -2.0 * near;
    } else {
      const nf = 1.0 / (near - far);
      out[10] = (far + near) * nf;
      out[14] = (2.0 * far * near) * nf;
    }
    return out;
  };
  const perspectiveInline = (fovRad, aspect, near, far) => {
    const f = 1.0 / MathC.tan(fovRad / 2);
    const out = new Float32ArrayC(16);
    out[0] = f / (aspect || 1);
    out[5] = f;
    out[11] = -1;
    if (far === Infinity) {
      out[10] = -1;
      out[14] = -2 * near;
    } else {
      const nf = 1 / (near - far);
      out[10] = (far + near) * nf;
      out[14] = 2 * far * near * nf;
    }
    return out;
  };
  const transformPoint = (m, p) => [
    m[0]*p[0] + m[4]*p[1] + m[8]*p[2] + m[12],
    m[1]*p[0] + m[5]*p[1] + m[9]*p[2] + m[13],
    m[2]*p[0] + m[6]*p[1] + m[10]*p[2] + m[14],
  ];
  const transformDir = (m, d) => [
    m[0]*d[0] + m[4]*d[1] + m[8]*d[2],
    m[1]*d[0] + m[5]*d[1] + m[9]*d[2],
    m[2]*d[0] + m[6]*d[1] + m[10]*d[2],
  ];

  // ---- XRRigidTransform -----------------------------------------------------------------------
  const transforms = new WeakMapC();
  class XRRigidTransform {
    constructor(position = undefined, orientation = undefined) {
      let px = 0, py = 0, pz = 0, pw = 1;
      if (position !== undefined && position !== null) {
        if (typeof position !== 'object') throw new TypeErrorC("Failed to construct 'XRRigidTransform': position is not an object.");
        px = position.x === undefined ? 0 : +position.x;
        py = position.y === undefined ? 0 : +position.y;
        pz = position.z === undefined ? 0 : +position.z;
        pw = position.w === undefined ? 1 : +position.w;
        if (!Number.isFinite(px) || !Number.isFinite(py) || !Number.isFinite(pz) || !Number.isFinite(pw)) {
          throw new TypeErrorC("Failed to construct 'XRRigidTransform': non-finite position.");
        }
        if (pw !== 1) throw new TypeErrorC("Failed to construct 'XRRigidTransform': position.w must be 1.");
      }
      let qx = 0, qy = 0, qz = 0, qw = 1;
      if (orientation !== undefined && orientation !== null) {
        if (typeof orientation !== 'object') throw new TypeErrorC("Failed to construct 'XRRigidTransform': orientation is not an object.");
        qx = orientation.x === undefined ? 0 : +orientation.x;
        qy = orientation.y === undefined ? 0 : +orientation.y;
        qz = orientation.z === undefined ? 0 : +orientation.z;
        qw = orientation.w === undefined ? 1 : +orientation.w;
        if (!Number.isFinite(qx) || !Number.isFinite(qy) || !Number.isFinite(qz) || !Number.isFinite(qw)) {
          throw new TypeErrorC("Failed to construct 'XRRigidTransform': non-finite orientation.");
        }
        const len = MathC.sqrt(qx * qx + qy * qy + qz * qz + qw * qw);
        if (len === 0 || !Number.isFinite(len) || MathC.fround(len) === 0 || MathC.hypot(MathC.fround(qx), MathC.fround(qy), MathC.fround(qz), MathC.fround(qw)) === 0) {
          throw dom("Failed to construct 'XRRigidTransform': orientation cannot have zero length.", 'InvalidStateError');
        }
        qx /= len; qy /= len; qz /= len; qw /= len;
      }
      const pos = new DOMPointReadOnlyC(px, py, pz, 1);
      const ori = new DOMPointReadOnlyC(qx, qy, qz, qw);
      const mat = matFromPosQuat(px, py, pz, qx, qy, qz, qw);
      transforms.set(this, { pos, ori, mat, inv: null });
    }
    get position() {
      const st = transforms.get(this);
      if (!st) throw new TypeErrorC('Illegal invocation');
      return st.pos;
    }
    get orientation() {
      const st = transforms.get(this);
      if (!st) throw new TypeErrorC('Illegal invocation');
      return st.ori;
    }
    get matrix() {
      const st = transforms.get(this);
      if (!st) throw new TypeErrorC('Illegal invocation');
      return st.mat;
    }
    get inverse() {
      const st = transforms.get(this);
      if (!st) throw new TypeErrorC('Illegal invocation');
      if (!st.inv) {
        const im = matInvRigid(st.mat);
        const [qx, qy, qz, qw] = quatFromMat(im);
        const inv = new XRRigidTransform({ x: im[12], y: im[13], z: im[14], w: 1 }, { x: qx, y: qy, z: qz, w: qw });
        transforms.get(inv).inv = this;
        st.inv = inv;
      }
      return st.inv;
    }
  }
  idl(XRRigidTransform, 'XRRigidTransform');
  const transformFromMat = (m) => {
    const [qx, qy, qz, qw] = quatFromMat(m);
    return new XRRigidTransform({ x: m[12], y: m[13], z: m[14], w: 1 }, { x: qx, y: qy, z: qz, w: qw });
  };

  // ---- XRRay ----------------------------------------------------------------------------------
  const rays = new WeakMapC();
  class XRRay {
    constructor(origin = undefined, direction = undefined) {
      let ox = 0, oy = 0, oz = 0;
      let dx = 0, dy = 0, dz = -1;
      if (origin instanceof XRRigidTransform) {
        const st = transforms.get(origin);
        ox = st.pos.x; oy = st.pos.y; oz = st.pos.z;
        const d = transformDir(st.mat, [0, 0, -1]);
        dx = d[0]; dy = d[1]; dz = d[2];
      } else {
        if (origin !== undefined && origin !== null) {
          if (typeof origin !== 'object') throw new TypeErrorC("Failed to construct 'XRRay': origin is not an object.");
          ox = origin.x === undefined ? 0 : +origin.x;
          oy = origin.y === undefined ? 0 : +origin.y;
          oz = origin.z === undefined ? 0 : +origin.z;
          const ow = origin.w === undefined ? 1 : +origin.w;
          if (!Number.isFinite(ox) || !Number.isFinite(oy) || !Number.isFinite(oz) || !Number.isFinite(ow)) {
            throw new TypeErrorC("Failed to construct 'XRRay': non-finite origin.");
          }
          if (ow !== 1) throw new TypeErrorC("Failed to construct 'XRRay': origin.w must be 1.");
        }
        if (direction !== undefined && direction !== null) {
          if (typeof direction !== 'object') throw new TypeErrorC("Failed to construct 'XRRay': direction is not an object.");
          dx = direction.x === undefined ? 0 : +direction.x;
          dy = direction.y === undefined ? 0 : +direction.y;
          dz = direction.z === undefined ? -1 : +direction.z;
          const dw = direction.w === undefined ? 0 : +direction.w;
          if (!Number.isFinite(dx) || !Number.isFinite(dy) || !Number.isFinite(dz) || !Number.isFinite(dw)) {
            throw new TypeErrorC("Failed to construct 'XRRay': non-finite direction.");
          }
          if (dw !== 0) throw new TypeErrorC("Failed to construct 'XRRay': direction.w must be 0.");
        }
      }
      const len = MathC.hypot(dx, dy, dz);
      if (len === 0) throw new TypeErrorC("Failed to construct 'XRRay': direction cannot be zero.");
      dx /= len; dy /= len; dz /= len;
      // Rotation from (0, 0, -1) to (dx, dy, dz)
      const dot = -dz;
      let qx = 0, qy = 0, qz = 0, qw = 1;
      if (dot < -0.999999) {
        qx = 0; qy = 1; qz = 0; qw = 0;
      } else if (dot < 0.999999) {
        // cross((0,0,-1), (dx,dy,dz)) = (dy, -dx, 0)
        qx = dy; qy = -dx; qz = 0; qw = 1 + dot;
        const ql = MathC.hypot(qx, qy, qz, qw);
        qx /= ql; qy /= ql; qz /= ql; qw /= ql;
      }
      const mat = matFromPosQuat(ox, oy, oz, qx, qy, qz, qw);
      rays.set(this, {
        origin: new DOMPointReadOnlyC(ox, oy, oz, 1),
        direction: new DOMPointReadOnlyC(dx, dy, dz, 0),
        matrix: mat,
      });
    }
    get origin() { const st = rays.get(this); if (!st) throw new TypeErrorC('Illegal invocation'); return st.origin; }
    get direction() { const st = rays.get(this); if (!st) throw new TypeErrorC('Illegal invocation'); return st.direction; }
    get matrix() { const st = rays.get(this); if (!st) throw new TypeErrorC('Illegal invocation'); return st.matrix; }
  }
  idl(XRRay, 'XRRay');

  // ---- Events ---------------------------------------------------------------------------------
  const xrEvents = new WeakMapC();
  class XRSessionEvent extends EventC {
    constructor(type, init) {
      if (arguments.length < 2 || !init || !init.session) throw new TypeErrorC("Failed to construct 'XRSessionEvent': session is required.");
      super(type, init);
      ownTag(this, new.target);
      xrEvents.set(this, { session: init.session });
    }
    get session() { return slot(xrEvents, this).session; }
  }
  idl(XRSessionEvent, 'XRSessionEvent');

  class XRInputSourceEvent extends EventC {
    constructor(type, init) {
      if (arguments.length < 2 || !init || !init.frame || !init.inputSource) throw new TypeErrorC("Failed to construct 'XRInputSourceEvent': frame and inputSource are required.");
      super(type, init);
      ownTag(this, new.target);
      xrEvents.set(this, { frame: init.frame, inputSource: init.inputSource });
    }
    get frame() { return slot(xrEvents, this).frame; }
    get inputSource() { return slot(xrEvents, this).inputSource; }
  }
  idl(XRInputSourceEvent, 'XRInputSourceEvent');

  class XRInputSourcesChangeEvent extends EventC {
    constructor(type, init) {
      if (arguments.length < 2 || !init || !init.session || !init.added || !init.removed) throw new TypeErrorC("Failed to construct 'XRInputSourcesChangeEvent': session, added, removed are required.");
      super(type, init);
      ownTag(this, new.target);
      xrEvents.set(this, {
        session: init.session,
        added: O.freeze(Array.from(init.added)),
        removed: O.freeze(Array.from(init.removed)),
      });
    }
    get session() { return slot(xrEvents, this).session; }
    get added() { return slot(xrEvents, this).added; }
    get removed() { return slot(xrEvents, this).removed; }
  }
  idl(XRInputSourcesChangeEvent, 'XRInputSourcesChangeEvent');

  class XRReferenceSpaceEvent extends EventC {
    constructor(type, init) {
      if (arguments.length < 2 || !init || !init.referenceSpace) throw new TypeErrorC("Failed to construct 'XRReferenceSpaceEvent': referenceSpace is required.");
      super(type, init);
      ownTag(this, new.target);
      xrEvents.set(this, {
        referenceSpace: init.referenceSpace,
        transform: init.transform || null,
      });
    }
    get referenceSpace() { return slot(xrEvents, this).referenceSpace; }
    get transform() { return slot(xrEvents, this).transform; }
  }
  idl(XRReferenceSpaceEvent, 'XRReferenceSpaceEvent');

  class XRVisibilityMaskChangeEvent extends EventC {
    constructor(type, init) {
      if (arguments.length < 2 || !init || !init.session || init.eye === undefined || init.index === undefined) {
        throw new TypeErrorC("Failed to construct 'XRVisibilityMaskChangeEvent': session, eye, index are required.");
      }
      super(type, init);
      ownTag(this, new.target);
      xrEvents.set(this, {
        session: init.session,
        eye: String(init.eye),
        index: init.index >>> 0,
        vertices: init.vertices instanceof Float32ArrayC ? init.vertices : new Float32ArrayC(init.vertices || 0),
        indices: init.indices instanceof Uint32Array ? init.indices : new Uint32Array(init.indices || 0),
      });
    }
    get session() { return slot(xrEvents, this).session; }
    get eye() { return slot(xrEvents, this).eye; }
    get index() { return slot(xrEvents, this).index; }
    get vertices() { return slot(xrEvents, this).vertices; }
    get indices() { return slot(xrEvents, this).indices; }
  }
  idl(XRVisibilityMaskChangeEvent, 'XRVisibilityMaskChangeEvent');

  class XRLayerEvent extends EventC {
    constructor(type, init) {
      if (arguments.length < 2 || !init || !init.layer) throw new TypeErrorC("Failed to construct 'XRLayerEvent': layer is required.");
      super(type, init);
      ownTag(this, new.target);
      xrEvents.set(this, { layer: init.layer });
    }
    get layer() { return slot(xrEvents, this).layer; }
  }
  idl(XRLayerEvent, 'XRLayerEvent');

  const xrPermStatuses = new WeakMapC();
  const BasePermStatus = typeof globalThis.PermissionStatus === 'function' ? globalThis.PermissionStatus : EventTargetC;
  class XRPermissionStatus extends BasePermStatus {
    constructor(t, granted = []) {
      if (t !== token) throw illegal('XRPermissionStatus');
      super();
      ownTag(this, new.target);
      xrPermStatuses.set(this, { granted: O.freeze(granted.slice()) });
    }
    get granted() { return slot(xrPermStatuses, this).granted; }
    set granted(v) { slot(xrPermStatuses, this).granted = O.freeze(Array.from(v || []).map(String)); }
  }
  idl(XRPermissionStatus, 'XRPermissionStatus');

  // ---- Spaces ---------------------------------------------------------------------------------
  const spaces = new WeakMapC();
  class XRSpace extends EventTargetC {
    constructor(t, info) {
      if (t !== token) throw illegal('XRSpace');
      super();
      ownTag(this, new.target);
      spaces.set(this, info);
    }
  }
  idl(XRSpace, 'XRSpace');

  class XRReferenceSpace extends XRSpace {
    constructor(t, info) {
      super(t, info);
    }
    getOffsetReferenceSpace(originOffset) {
      const st = spaces.get(this);
      if (!st) throw new TypeErrorC('Illegal invocation');
      if (!(originOffset instanceof XRRigidTransform)) {
        throw new TypeErrorC("Failed to execute 'getOffsetReferenceSpace' on 'XRReferenceSpace': parameter 1 is not of type 'XRRigidTransform'.");
      }
      const newOffset = matMul(st.offset || matIdentity(), originOffset.matrix);
      const childInfo = O.assign({}, st, { offset: newOffset, handlers: null });
      if (this instanceof XRBoundedReferenceSpace) {
        return new XRBoundedReferenceSpace(token, childInfo);
      }
      return new XRReferenceSpace(token, childInfo);
    }
  }
  handler(XRReferenceSpace, 'reset', (o) => spaces.get(o));
  idl(XRReferenceSpace, 'XRReferenceSpace');

  class XRBoundedReferenceSpace extends XRReferenceSpace {
    constructor(t, info) {
      super(t, info);
    }
    get boundsGeometry() {
      const st = spaces.get(this);
      const dev = st.session ? sessions.get(st.session).device : null;
      const raw = (dev && dev.boundsGeometry) || st.boundsGeometry || [];
      const invOff = matInvRigid(st.offset || matIdentity());
      return O.freeze(raw.map((p) => {
        const pt = transformPoint(invOff, [p.x || 0, p.y || 0, p.z || 0]);
        return new DOMPointReadOnlyC(pt[0], pt[1], pt[2], 1);
      }));
    }
  }
  idl(XRBoundedReferenceSpace, 'XRBoundedReferenceSpace');

  class XRJointSpace extends XRSpace {
    constructor(t, info) {
      super(t, info);
    }
    get jointName() { return spaces.get(this).jointName; }
  }
  idl(XRJointSpace, 'XRJointSpace');

  // ---- Poses, Views, Viewports ----------------------------------------------------------------
  const xrPoses = new WeakMapC();
  class XRPose {
    constructor(t, transform, emulatedPosition = false, linearVelocity = null, angularVelocity = null, extra = {}) {
      if (t !== token) throw illegal('XRPose');
      xrPoses.set(this, O.assign({
        transform,
        emulatedPosition: !!emulatedPosition,
        linearVelocity,
        angularVelocity,
      }, extra));
    }
    get transform() { return slot(xrPoses, this).transform; }
    get emulatedPosition() { return slot(xrPoses, this).emulatedPosition; }
    get linearVelocity() { return slot(xrPoses, this).linearVelocity; }
    get angularVelocity() { return slot(xrPoses, this).angularVelocity; }
  }
  idl(XRPose, 'XRPose');

  class XRJointPose extends XRPose {
    constructor(t, transform, radius = 0.01) {
      super(t, transform, false, null, null, { radius });
    }
    get radius() { return slot(xrPoses, this).radius; }
  }
  idl(XRJointPose, 'XRJointPose');

  class XRViewerPose extends XRPose {
    constructor(t, transform, views, emulatedPosition = false) {
      super(t, transform, emulatedPosition, null, null, { views: O.freeze(views) });
    }
    get views() { return slot(xrPoses, this).views; }
  }
  idl(XRViewerPose, 'XRViewerPose');

  const xrCameras = new WeakMapC();
  class XRCamera {
    constructor(t, width, height) {
      if (t !== token) throw illegal('XRCamera');
      xrCameras.set(this, { width, height });
    }
    get width() { return slot(xrCameras, this).width; }
    get height() { return slot(xrCameras, this).height; }
  }
  idl(XRCamera, 'XRCamera');

  const xrViews = new WeakMapC();
  class XRView {
    constructor(t, info) {
      if (t !== token) throw illegal('XRView');
      xrViews.set(this, info);
    }
    get eye() { return slot(xrViews, this).eye; }
    get index() { return slot(xrViews, this).index ?? 0; }
    get projectionMatrix() { return slot(xrViews, this).projectionMatrix; }
    get transform() { return slot(xrViews, this).transform; }
    get recommendedViewportScale() { return slot(xrViews, this).recommendedViewportScale; }
    get isFirstPersonObserver() { return !!slot(xrViews, this).isFirstPersonObserver; }
    get camera() { return slot(xrViews, this).camera || null; }
    requestViewportScale(scale) {
      const st = slot(xrViews, this);
      const ss = sessions.get(st.session);
      if (scale === null || scale === undefined) {
        st.requestedScale = null;
        if (ss) ss.requestedViewportScale = null;
        return;
      }
      const n = +scale;
      if (n <= 0 || n > 1 || Number.isNaN(n)) return;
      st.requestedScale = n;
      if (ss) ss.requestedViewportScale = n;
    }
  }
  idl(XRView, 'XRView');

  const xrViewports = new WeakMapC();
  class XRViewport {
    constructor(t, x, y, width, height) {
      if (t !== token) throw illegal('XRViewport');
      xrViewports.set(this, { x, y, width, height });
    }
    get x() { return slot(xrViewports, this).x; }
    get y() { return slot(xrViewports, this).y; }
    get width() { return slot(xrViewports, this).width; }
    get height() { return slot(xrViewports, this).height; }
  }
  idl(XRViewport, 'XRViewport');

  // ---- Input Sources & Hand -------------------------------------------------------------------
  const JOINT_NAMES = [
    'wrist',
    'thumb-metacarpal', 'thumb-phalanx-proximal', 'thumb-phalanx-distal', 'thumb-tip',
    'index-finger-metacarpal', 'index-finger-phalanx-proximal', 'index-finger-phalanx-intermediate', 'index-finger-phalanx-distal', 'index-finger-tip',
    'middle-finger-metacarpal', 'middle-finger-phalanx-proximal', 'middle-finger-phalanx-intermediate', 'middle-finger-phalanx-distal', 'middle-finger-tip',
    'ring-finger-metacarpal', 'ring-finger-phalanx-proximal', 'ring-finger-phalanx-intermediate', 'ring-finger-phalanx-distal', 'ring-finger-tip',
    'pinky-finger-metacarpal', 'pinky-finger-phalanx-proximal', 'pinky-finger-phalanx-intermediate', 'pinky-finger-phalanx-distal', 'pinky-finger-tip',
  ];
  class XRHand {
    constructor(t, map) {
      if (t !== token) throw illegal('XRHand');
      this._map = map;
    }
    get size() { return this._map.size; }
    get(k) { return this._map.get(k); }
    has(k) { return this._map.has(k); }
    keys() { return this._map.keys(); }
    values() { return this._map.values(); }
    entries() { return this._map.entries(); }
    forEach(cb, thisArg = undefined) { this._map.forEach((v, k) => cb.call(thisArg, v, k, this)); }
  }
  O.defineProperty(XRHand.prototype, Symbol.iterator, { value: XRHand.prototype.entries, writable: true, configurable: true, enumerable: false });
  idl(XRHand, 'XRHand');

  const inputSourcesMap = new WeakMapC();
  class XRInputSource {
    constructor(t, info) {
      if (t !== token) throw illegal('XRInputSource');
      inputSourcesMap.set(this, info);
    }
    get handedness() { return slot(inputSourcesMap, this).handedness; }
    get targetRayMode() { return slot(inputSourcesMap, this).targetRayMode; }
    get targetRaySpace() { return slot(inputSourcesMap, this).targetRaySpace; }
    get gripSpace() { return slot(inputSourcesMap, this).gripSpace; }
    get profiles() { return slot(inputSourcesMap, this).profiles; }
    get gamepad() { return slot(inputSourcesMap, this).gamepad || null; }
    get hand() { return slot(inputSourcesMap, this).hand || null; }
    get skipRendering() { return !!slot(inputSourcesMap, this).skipRendering; }
  }
  idl(XRInputSource, 'XRInputSource');

  class XRInputSourceArray {
    constructor(t, list) {
      if (t !== token) throw illegal('XRInputSourceArray');
      this._list = list;
      return new Proxy(this, {
        get(target, prop, receiver) {
          if (typeof prop === 'string' && /^\d+$/.test(prop)) {
            return target._list[+prop];
          }
          if (prop === 'length') return target._list.length;
          const v = Reflect.get(target, prop, receiver);
          if (v === Array.prototype[prop]) return v;
          return typeof v === 'function' ? v.bind(target) : v;
        },
        has(target, prop) {
          if (typeof prop === 'string' && /^\d+$/.test(prop)) return +prop < target._list.length;
          return prop in target;
        },
        ownKeys(target) {
          const keys = [];
          for (let i = 0; i < target._list.length; i++) keys.push(String(i));
          return keys;
        },
        getOwnPropertyDescriptor(target, prop) {
          if (typeof prop === 'string' && /^\d+$/.test(prop) && +prop < target._list.length) {
            return { enumerable: true, configurable: true, value: target._list[+prop] };
          }
          return Reflect.getOwnPropertyDescriptor(target, prop);
        },
      });
    }
    get length() { return this._list.length; }
  }
  for (const m of ['entries', 'keys', 'values', 'forEach', Symbol.iterator]) {
    O.defineProperty(XRInputSourceArray.prototype, m, { value: Array.prototype[m], writable: true, configurable: true, enumerable: typeof m === 'string' });
  }
  O.defineProperty(XRInputSourceArray.prototype, Symbol.toStringTag, { value: 'XRInputSourceArray', configurable: true });
  O.defineProperty(XRInputSourceArray.prototype, 'length', { enumerable: true, configurable: true, get: O.getOwnPropertyDescriptor(XRInputSourceArray.prototype, 'length').get });

  // ---- Lightweight WebGL1 / WebGL2 Context ----------------------------------------------------
  const glContexts = new WeakMapC();
  const glFramebuffers = new WeakMapC();
  const glLabels = new WeakMapC();
  const glActiveInfos = new WeakMapC();
  const glPrecisionFormats = new WeakMapC();
  const glOf = (self) => {
    const st = glContexts.get(self);
    if (!st) throw new TypeErrorC('Illegal invocation');
    return st;
  };
  const invocation = () => new TypeErrorC('Illegal invocation');
  const namedGetter = (proto, prop, fn) => {
    O.defineProperty(fn, 'name', { value: 'get ' + prop, configurable: true });
    O.defineProperty(proto, prop, { get: fn, enumerable: true, configurable: true });
  };
  const namedAccessor = (proto, prop, getFn, setFn) => {
    O.defineProperty(getFn, 'name', { value: 'get ' + prop, configurable: true });
    O.defineProperty(setFn, 'name', { value: 'set ' + prop, configurable: true });
    O.defineProperty(proto, prop, { get: getFn, set: setFn, enumerable: true, configurable: true });
  };

  class WebGLObject {
    constructor() {
      if (arguments[0] !== token) throw illegal('WebGLObject');
      glLabels.set(this, '');
    }
  }
  namedAccessor(
    WebGLObject.prototype,
    'label',
    function() {
      if (!glLabels.has(this)) throw invocation();
      return glLabels.get(this);
    },
    function(v) {
      if (!glLabels.has(this)) throw invocation();
      glLabels.set(this, String(v));
    },
  );
  idl(WebGLObject, 'WebGLObject', true);

  class WebGLFramebuffer extends WebGLObject {
    constructor() {
      super(arguments[0]);
      glFramebuffers.set(this, O.assign({ attachments: new MapC() }, arguments[1] || {}));
    }
  }
  class WebGLTexture extends WebGLObject {
    constructor() {
      super(arguments[0]);
      this._info = O.assign({ levels: new MapC(), rgba: null, width: 0, height: 0, effectiveFormat: 0 }, arguments[1] || {});
    }
  }
  class WebGLRenderbuffer extends WebGLObject { constructor() { super(arguments[0]); } }
  class WebGLBuffer extends WebGLObject { constructor() { super(arguments[0]); } }
  class WebGLShader extends WebGLObject { constructor() { super(arguments[0]); this._type = arguments[1]; this._source = ''; } }
  class WebGLProgram extends WebGLObject {
    constructor() {
      super(arguments[0]);
      this._shaders = new SetC();
      this._activeUniforms = [];
      this._uniformLocs = new MapC();
      this._uniformValues = new MapC();
      this._attribLocs = new MapC();
      this._linked = false;
    }
  }
  class WebGLQuery extends WebGLObject { constructor() { super(arguments[0]); } }
  class WebGLSampler extends WebGLObject { constructor() { super(arguments[0]); } }
  class WebGLSync extends WebGLObject { constructor() { super(arguments[0]); } }
  class WebGLTransformFeedback extends WebGLObject { constructor() { super(arguments[0]); } }
  class WebGLVertexArrayObject extends WebGLObject { constructor() { super(arguments[0]); } }

  class WebGLUniformLocation { constructor() { if (arguments[0] !== token) throw illegal('WebGLUniformLocation'); this._name = arguments[1] === undefined ? '' : arguments[1]; } }
  class WebGLActiveInfo {
    constructor() {
      if (arguments[0] !== token) throw illegal('WebGLActiveInfo');
      glActiveInfos.set(this, { name: arguments[1], size: arguments[2], type: arguments[3] });
    }
  }
  for (const prop of ['size', 'type', 'name']) {
    namedGetter(WebGLActiveInfo.prototype, prop, function() {
      const info = glActiveInfos.get(this);
      if (!info) throw invocation();
      return info[prop];
    });
  }
  class WebGLShaderPrecisionFormat {
    constructor() {
      if (arguments[0] !== token) throw illegal('WebGLShaderPrecisionFormat');
      glPrecisionFormats.set(this, { rangeMin: arguments[1], rangeMax: arguments[2], precision: arguments[3] });
    }
  }
  for (const prop of ['rangeMin', 'rangeMax', 'precision']) {
    namedGetter(WebGLShaderPrecisionFormat.prototype, prop, function() {
      const info = glPrecisionFormats.get(this);
      if (!info) throw invocation();
      return info[prop];
    });
  }
  class WebGLContextEvent extends EventC {
    #statusMessage;
    constructor(type, eventInit = {}) {
      if (arguments.length < 1) throw new TypeErrorC("Failed to construct 'WebGLContextEvent': 1 argument required, but only 0 present.");
      if (eventInit !== null && typeof eventInit !== 'object') {
        throw new TypeErrorC("Failed to construct 'WebGLContextEvent': The provided value is not of type 'WebGLContextEventInit'.");
      }
      const init = eventInit === null ? {} : eventInit;
      super(type, init);
      ownTag(this, new.target);
      this.#statusMessage = init.statusMessage === undefined ? '' : String(init.statusMessage);
    }
    get statusMessage() { return this.#statusMessage; }
  }
  O.defineProperty(WebGLContextEvent, 'length', { value: 1, configurable: true });
  idl(WebGLContextEvent, 'WebGLContextEvent');

  for (const [c, n] of [
    [WebGLFramebuffer, 'WebGLFramebuffer'], [WebGLTexture, 'WebGLTexture'], [WebGLRenderbuffer, 'WebGLRenderbuffer'],
    [WebGLBuffer, 'WebGLBuffer'], [WebGLShader, 'WebGLShader'], [WebGLProgram, 'WebGLProgram'],
    [WebGLQuery, 'WebGLQuery'], [WebGLSampler, 'WebGLSampler'], [WebGLSync, 'WebGLSync'],
    [WebGLTransformFeedback, 'WebGLTransformFeedback'], [WebGLVertexArrayObject, 'WebGLVertexArrayObject'],
    [WebGLUniformLocation, 'WebGLUniformLocation'], [WebGLActiveInfo, 'WebGLActiveInfo'],
    [WebGLShaderPrecisionFormat, 'WebGLShaderPrecisionFormat'],
  ]) idl(c, n, true);

  const GL1_CONSTS = {
    DEPTH_BUFFER_BIT: 0x00000100, STENCIL_BUFFER_BIT: 0x00000400, COLOR_BUFFER_BIT: 0x00004000, POINTS: 0x0000,
    LINES: 0x0001, LINE_LOOP: 0x0002, LINE_STRIP: 0x0003, TRIANGLES: 0x0004,
    TRIANGLE_STRIP: 0x0005, TRIANGLE_FAN: 0x0006, ZERO: 0, ONE: 1,
    SRC_COLOR: 0x0300, ONE_MINUS_SRC_COLOR: 0x0301, SRC_ALPHA: 0x0302, ONE_MINUS_SRC_ALPHA: 0x0303,
    DST_ALPHA: 0x0304, ONE_MINUS_DST_ALPHA: 0x0305, DST_COLOR: 0x0306, ONE_MINUS_DST_COLOR: 0x0307,
    SRC_ALPHA_SATURATE: 0x0308, FUNC_ADD: 0x8006, BLEND_EQUATION: 0x8009, BLEND_EQUATION_RGB: 0x8009,
    BLEND_EQUATION_ALPHA: 0x883D, FUNC_SUBTRACT: 0x800A, FUNC_REVERSE_SUBTRACT: 0x800B, BLEND_DST_RGB: 0x80C8,
    BLEND_SRC_RGB: 0x80C9, BLEND_DST_ALPHA: 0x80CA, BLEND_SRC_ALPHA: 0x80CB, CONSTANT_COLOR: 0x8001,
    ONE_MINUS_CONSTANT_COLOR: 0x8002, CONSTANT_ALPHA: 0x8003, ONE_MINUS_CONSTANT_ALPHA: 0x8004, BLEND_COLOR: 0x8005,
    ARRAY_BUFFER: 0x8892, ELEMENT_ARRAY_BUFFER: 0x8893, ARRAY_BUFFER_BINDING: 0x8894, ELEMENT_ARRAY_BUFFER_BINDING: 0x8895,
    STREAM_DRAW: 0x88E0, STATIC_DRAW: 0x88E4, DYNAMIC_DRAW: 0x88E8, BUFFER_SIZE: 0x8764,
    BUFFER_USAGE: 0x8765, CURRENT_VERTEX_ATTRIB: 0x8626, FRONT: 0x0404, BACK: 0x0405,
    FRONT_AND_BACK: 0x0408, CULL_FACE: 0x0B44, BLEND: 0x0BE2, DITHER: 0x0BD0,
    STENCIL_TEST: 0x0B90, DEPTH_TEST: 0x0B71, SCISSOR_TEST: 0x0C11, POLYGON_OFFSET_FILL: 0x8037,
    SAMPLE_ALPHA_TO_COVERAGE: 0x809E, SAMPLE_COVERAGE: 0x80A0, NO_ERROR: 0, INVALID_ENUM: 0x0500,
    INVALID_VALUE: 0x0501, INVALID_OPERATION: 0x0502, OUT_OF_MEMORY: 0x0505, CW: 0x0900,
    CCW: 0x0901, LINE_WIDTH: 0x0B21, ALIASED_POINT_SIZE_RANGE: 0x846D, ALIASED_LINE_WIDTH_RANGE: 0x846E,
    CULL_FACE_MODE: 0x0B45, FRONT_FACE: 0x0B46, DEPTH_RANGE: 0x0B70, DEPTH_WRITEMASK: 0x0B72,
    DEPTH_CLEAR_VALUE: 0x0B73, DEPTH_FUNC: 0x0B74, STENCIL_CLEAR_VALUE: 0x0B91, STENCIL_FUNC: 0x0B92,
    STENCIL_FAIL: 0x0B94, STENCIL_PASS_DEPTH_FAIL: 0x0B95, STENCIL_PASS_DEPTH_PASS: 0x0B96, STENCIL_REF: 0x0B97,
    STENCIL_VALUE_MASK: 0x0B93, STENCIL_WRITEMASK: 0x0B98, STENCIL_BACK_FUNC: 0x8800, STENCIL_BACK_FAIL: 0x8801,
    STENCIL_BACK_PASS_DEPTH_FAIL: 0x8802, STENCIL_BACK_PASS_DEPTH_PASS: 0x8803, STENCIL_BACK_REF: 0x8CA3, STENCIL_BACK_VALUE_MASK: 0x8CA4,
    STENCIL_BACK_WRITEMASK: 0x8CA5, VIEWPORT: 0x0BA2, SCISSOR_BOX: 0x0C10, COLOR_CLEAR_VALUE: 0x0C22,
    COLOR_WRITEMASK: 0x0C23, UNPACK_ALIGNMENT: 0x0CF5, PACK_ALIGNMENT: 0x0D05, MAX_TEXTURE_SIZE: 0x0D33,
    MAX_VIEWPORT_DIMS: 0x0D3A, SUBPIXEL_BITS: 0x0D50, RED_BITS: 0x0D52, GREEN_BITS: 0x0D53,
    BLUE_BITS: 0x0D54, ALPHA_BITS: 0x0D55, DEPTH_BITS: 0x0D56, STENCIL_BITS: 0x0D57,
    POLYGON_OFFSET_UNITS: 0x2A00, POLYGON_OFFSET_FACTOR: 0x8038, TEXTURE_BINDING_2D: 0x8069, SAMPLE_BUFFERS: 0x80A8,
    SAMPLES: 0x80A9, SAMPLE_COVERAGE_VALUE: 0x80AA, SAMPLE_COVERAGE_INVERT: 0x80AB, COMPRESSED_TEXTURE_FORMATS: 0x86A3,
    DONT_CARE: 0x1100, FASTEST: 0x1101, NICEST: 0x1102, GENERATE_MIPMAP_HINT: 0x8192,
    BYTE: 0x1400, UNSIGNED_BYTE: 0x1401, SHORT: 0x1402, UNSIGNED_SHORT: 0x1403,
    INT: 0x1404, UNSIGNED_INT: 0x1405, FLOAT: 0x1406, DEPTH_COMPONENT: 0x1902,
    ALPHA: 0x1906, RGB: 0x1907, RGBA: 0x1908, LUMINANCE: 0x1909,
    LUMINANCE_ALPHA: 0x190A, UNSIGNED_SHORT_4_4_4_4: 0x8033, UNSIGNED_SHORT_5_5_5_1: 0x8034, UNSIGNED_SHORT_5_6_5: 0x8363,
    FRAGMENT_SHADER: 0x8B30, VERTEX_SHADER: 0x8B31, MAX_VERTEX_ATTRIBS: 0x8869, MAX_VERTEX_UNIFORM_VECTORS: 0x8DFB,
    MAX_VARYING_VECTORS: 0x8DFC, MAX_COMBINED_TEXTURE_IMAGE_UNITS: 0x8B4D, MAX_VERTEX_TEXTURE_IMAGE_UNITS: 0x8B4C, MAX_TEXTURE_IMAGE_UNITS: 0x8872,
    MAX_FRAGMENT_UNIFORM_VECTORS: 0x8DFD, SHADER_TYPE: 0x8B4F, DELETE_STATUS: 0x8B80, LINK_STATUS: 0x8B82,
    VALIDATE_STATUS: 0x8B83, ATTACHED_SHADERS: 0x8B85, ACTIVE_UNIFORMS: 0x8B86, ACTIVE_ATTRIBUTES: 0x8B89,
    SHADING_LANGUAGE_VERSION: 0x8B8C, CURRENT_PROGRAM: 0x8B8D, NEVER: 0x0200, LESS: 0x0201,
    EQUAL: 0x0202, LEQUAL: 0x0203, GREATER: 0x0204, NOTEQUAL: 0x0205,
    GEQUAL: 0x0206, ALWAYS: 0x0207, KEEP: 0x1E00, REPLACE: 0x1E01,
    INCR: 0x1E02, DECR: 0x1E03, INVERT: 0x150A, INCR_WRAP: 0x8507,
    DECR_WRAP: 0x8508, VENDOR: 0x1F00, RENDERER: 0x1F01, VERSION: 0x1F02,
    NEAREST: 0x2600, LINEAR: 0x2601, NEAREST_MIPMAP_NEAREST: 0x2700, LINEAR_MIPMAP_NEAREST: 0x2701,
    NEAREST_MIPMAP_LINEAR: 0x2702, LINEAR_MIPMAP_LINEAR: 0x2703, TEXTURE_MAG_FILTER: 0x2800, TEXTURE_MIN_FILTER: 0x2801,
    TEXTURE_WRAP_S: 0x2802, TEXTURE_WRAP_T: 0x2803, TEXTURE_2D: 0x0DE1, TEXTURE: 0x1702,
    TEXTURE_CUBE_MAP: 0x8513, TEXTURE_BINDING_CUBE_MAP: 0x8514, TEXTURE_CUBE_MAP_POSITIVE_X: 0x8515, TEXTURE_CUBE_MAP_NEGATIVE_X: 0x8516,
    TEXTURE_CUBE_MAP_POSITIVE_Y: 0x8517, TEXTURE_CUBE_MAP_NEGATIVE_Y: 0x8518, TEXTURE_CUBE_MAP_POSITIVE_Z: 0x8519, TEXTURE_CUBE_MAP_NEGATIVE_Z: 0x851A,
    MAX_CUBE_MAP_TEXTURE_SIZE: 0x851C, TEXTURE0: 0x84C0, TEXTURE1: 0x84C1, TEXTURE2: 0x84C2,
    TEXTURE3: 0x84C3, TEXTURE4: 0x84C4, TEXTURE5: 0x84C5, TEXTURE6: 0x84C6,
    TEXTURE7: 0x84C7, TEXTURE8: 0x84C8, TEXTURE9: 0x84C9, TEXTURE10: 0x84CA,
    TEXTURE11: 0x84CB, TEXTURE12: 0x84CC, TEXTURE13: 0x84CD, TEXTURE14: 0x84CE,
    TEXTURE15: 0x84CF, TEXTURE16: 0x84D0, TEXTURE17: 0x84D1, TEXTURE18: 0x84D2,
    TEXTURE19: 0x84D3, TEXTURE20: 0x84D4, TEXTURE21: 0x84D5, TEXTURE22: 0x84D6,
    TEXTURE23: 0x84D7, TEXTURE24: 0x84D8, TEXTURE25: 0x84D9, TEXTURE26: 0x84DA,
    TEXTURE27: 0x84DB, TEXTURE28: 0x84DC, TEXTURE29: 0x84DD, TEXTURE30: 0x84DE,
    TEXTURE31: 0x84DF, ACTIVE_TEXTURE: 0x84E0, REPEAT: 0x2901, CLAMP_TO_EDGE: 0x812F,
    MIRRORED_REPEAT: 0x8370, FLOAT_VEC2: 0x8B50, FLOAT_VEC3: 0x8B51, FLOAT_VEC4: 0x8B52,
    INT_VEC2: 0x8B53, INT_VEC3: 0x8B54, INT_VEC4: 0x8B55, BOOL: 0x8B56,
    BOOL_VEC2: 0x8B57, BOOL_VEC3: 0x8B58, BOOL_VEC4: 0x8B59, FLOAT_MAT2: 0x8B5A,
    FLOAT_MAT3: 0x8B5B, FLOAT_MAT4: 0x8B5C, SAMPLER_2D: 0x8B5E, SAMPLER_CUBE: 0x8B60,
    VERTEX_ATTRIB_ARRAY_ENABLED: 0x8622, VERTEX_ATTRIB_ARRAY_SIZE: 0x8623, VERTEX_ATTRIB_ARRAY_STRIDE: 0x8624, VERTEX_ATTRIB_ARRAY_TYPE: 0x8625,
    VERTEX_ATTRIB_ARRAY_NORMALIZED: 0x886A, VERTEX_ATTRIB_ARRAY_POINTER: 0x8645, VERTEX_ATTRIB_ARRAY_BUFFER_BINDING: 0x889F, IMPLEMENTATION_COLOR_READ_TYPE: 0x8B9A,
    IMPLEMENTATION_COLOR_READ_FORMAT: 0x8B9B, COMPILE_STATUS: 0x8B81, LOW_FLOAT: 0x8DF0, MEDIUM_FLOAT: 0x8DF1,
    HIGH_FLOAT: 0x8DF2, LOW_INT: 0x8DF3, MEDIUM_INT: 0x8DF4, HIGH_INT: 0x8DF5,
    FRAMEBUFFER: 0x8D40, RENDERBUFFER: 0x8D41, RGBA4: 0x8056, RGB5_A1: 0x8057,
    RGBA8: 0x8058, RGB565: 0x8D62, DEPTH_COMPONENT16: 0x81A5, STENCIL_INDEX8: 0x8D48,
    DEPTH_STENCIL: 0x84F9, RENDERBUFFER_WIDTH: 0x8D42, RENDERBUFFER_HEIGHT: 0x8D43, RENDERBUFFER_INTERNAL_FORMAT: 0x8D44,
    RENDERBUFFER_RED_SIZE: 0x8D50, RENDERBUFFER_GREEN_SIZE: 0x8D51, RENDERBUFFER_BLUE_SIZE: 0x8D52, RENDERBUFFER_ALPHA_SIZE: 0x8D53,
    RENDERBUFFER_DEPTH_SIZE: 0x8D54, RENDERBUFFER_STENCIL_SIZE: 0x8D55, FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE: 0x8CD0, FRAMEBUFFER_ATTACHMENT_OBJECT_NAME: 0x8CD1,
    FRAMEBUFFER_ATTACHMENT_TEXTURE_LEVEL: 0x8CD2, FRAMEBUFFER_ATTACHMENT_TEXTURE_CUBE_MAP_FACE: 0x8CD3, COLOR_ATTACHMENT0: 0x8CE0, DEPTH_ATTACHMENT: 0x8D00,
    STENCIL_ATTACHMENT: 0x8D20, DEPTH_STENCIL_ATTACHMENT: 0x821A, NONE: 0, FRAMEBUFFER_COMPLETE: 0x8CD5,
    FRAMEBUFFER_INCOMPLETE_ATTACHMENT: 0x8CD6, FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT: 0x8CD7, FRAMEBUFFER_INCOMPLETE_DIMENSIONS: 0x8CD9, FRAMEBUFFER_UNSUPPORTED: 0x8CDD,
    FRAMEBUFFER_BINDING: 0x8CA6, RENDERBUFFER_BINDING: 0x8CA7, MAX_RENDERBUFFER_SIZE: 0x84E8, INVALID_FRAMEBUFFER_OPERATION: 0x0506,
    UNPACK_FLIP_Y_WEBGL: 0x9240, UNPACK_PREMULTIPLY_ALPHA_WEBGL: 0x9241, CONTEXT_LOST_WEBGL: 0x9242, UNPACK_COLORSPACE_CONVERSION_WEBGL: 0x9243,
    BROWSER_DEFAULT_WEBGL: 0x9244,
  };
  const GL2_ONLY_CONSTS = {
    READ_BUFFER: 0x0C02, UNPACK_ROW_LENGTH: 0x0CF2, UNPACK_SKIP_ROWS: 0x0CF3, UNPACK_SKIP_PIXELS: 0x0CF4,
    PACK_ROW_LENGTH: 0x0D02, PACK_SKIP_ROWS: 0x0D03, PACK_SKIP_PIXELS: 0x0D04, COLOR: 0x1800,
    DEPTH: 0x1801, STENCIL: 0x1802, RED: 0x1903, RGB8: 0x8051,
    RGB10_A2: 0x8059, TEXTURE_BINDING_3D: 0x806A, UNPACK_SKIP_IMAGES: 0x806D, UNPACK_IMAGE_HEIGHT: 0x806E,
    TEXTURE_3D: 0x806F, TEXTURE_WRAP_R: 0x8072, MAX_3D_TEXTURE_SIZE: 0x8073, UNSIGNED_INT_2_10_10_10_REV: 0x8368,
    MAX_ELEMENTS_VERTICES: 0x80E8, MAX_ELEMENTS_INDICES: 0x80E9, TEXTURE_MIN_LOD: 0x813A, TEXTURE_MAX_LOD: 0x813B,
    TEXTURE_BASE_LEVEL: 0x813C, TEXTURE_MAX_LEVEL: 0x813D, MIN: 0x8007, MAX: 0x8008,
    DEPTH_COMPONENT24: 0x81A6, MAX_TEXTURE_LOD_BIAS: 0x84FD, TEXTURE_COMPARE_MODE: 0x884C, TEXTURE_COMPARE_FUNC: 0x884D,
    CURRENT_QUERY: 0x8865, QUERY_RESULT: 0x8866, QUERY_RESULT_AVAILABLE: 0x8867, STREAM_READ: 0x88E1,
    STREAM_COPY: 0x88E2, STATIC_READ: 0x88E5, STATIC_COPY: 0x88E6, DYNAMIC_READ: 0x88E9,
    DYNAMIC_COPY: 0x88EA, MAX_DRAW_BUFFERS: 0x8824, DRAW_BUFFER0: 0x8825, DRAW_BUFFER1: 0x8826,
    DRAW_BUFFER2: 0x8827, DRAW_BUFFER3: 0x8828, DRAW_BUFFER4: 0x8829, DRAW_BUFFER5: 0x882A,
    DRAW_BUFFER6: 0x882B, DRAW_BUFFER7: 0x882C, DRAW_BUFFER8: 0x882D, DRAW_BUFFER9: 0x882E,
    DRAW_BUFFER10: 0x882F, DRAW_BUFFER11: 0x8830, DRAW_BUFFER12: 0x8831, DRAW_BUFFER13: 0x8832,
    DRAW_BUFFER14: 0x8833, DRAW_BUFFER15: 0x8834, MAX_FRAGMENT_UNIFORM_COMPONENTS: 0x8B49, MAX_VERTEX_UNIFORM_COMPONENTS: 0x8B4A,
    SAMPLER_3D: 0x8B5F, SAMPLER_2D_SHADOW: 0x8B62, FRAGMENT_SHADER_DERIVATIVE_HINT: 0x8B8B, PIXEL_PACK_BUFFER: 0x88EB,
    PIXEL_UNPACK_BUFFER: 0x88EC, PIXEL_PACK_BUFFER_BINDING: 0x88ED, PIXEL_UNPACK_BUFFER_BINDING: 0x88EF, FLOAT_MAT2x3: 0x8B65,
    FLOAT_MAT2x4: 0x8B66, FLOAT_MAT3x2: 0x8B67, FLOAT_MAT3x4: 0x8B68, FLOAT_MAT4x2: 0x8B69,
    FLOAT_MAT4x3: 0x8B6A, SRGB: 0x8C40, SRGB8: 0x8C41, SRGB8_ALPHA8: 0x8C43,
    COMPARE_REF_TO_TEXTURE: 0x884E, RGBA32F: 0x8814, RGB32F: 0x8815, RGBA16F: 0x881A,
    RGB16F: 0x881B, VERTEX_ATTRIB_ARRAY_INTEGER: 0x88FD, MAX_ARRAY_TEXTURE_LAYERS: 0x88FF, MIN_PROGRAM_TEXEL_OFFSET: 0x8904,
    MAX_PROGRAM_TEXEL_OFFSET: 0x8905, MAX_VARYING_COMPONENTS: 0x8B4B, TEXTURE_2D_ARRAY: 0x8C1A, TEXTURE_BINDING_2D_ARRAY: 0x8C1D,
    R11F_G11F_B10F: 0x8C3A, UNSIGNED_INT_10F_11F_11F_REV: 0x8C3B, RGB9_E5: 0x8C3D, UNSIGNED_INT_5_9_9_9_REV: 0x8C3E,
    TRANSFORM_FEEDBACK_BUFFER_MODE: 0x8C7F, MAX_TRANSFORM_FEEDBACK_SEPARATE_COMPONENTS: 0x8C80, TRANSFORM_FEEDBACK_VARYINGS: 0x8C83, TRANSFORM_FEEDBACK_BUFFER_START: 0x8C84,
    TRANSFORM_FEEDBACK_BUFFER_SIZE: 0x8C85, TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN: 0x8C88, RASTERIZER_DISCARD: 0x8C89, MAX_TRANSFORM_FEEDBACK_INTERLEAVED_COMPONENTS: 0x8C8A,
    MAX_TRANSFORM_FEEDBACK_SEPARATE_ATTRIBS: 0x8C8B, INTERLEAVED_ATTRIBS: 0x8C8C, SEPARATE_ATTRIBS: 0x8C8D, TRANSFORM_FEEDBACK_BUFFER: 0x8C8E,
    TRANSFORM_FEEDBACK_BUFFER_BINDING: 0x8C8F, RGBA32UI: 0x8D70, RGB32UI: 0x8D71, RGBA16UI: 0x8D76,
    RGB16UI: 0x8D77, RGBA8UI: 0x8D7C, RGB8UI: 0x8D7D, RGBA32I: 0x8D82,
    RGB32I: 0x8D83, RGBA16I: 0x8D88, RGB16I: 0x8D89, RGBA8I: 0x8D8E,
    RGB8I: 0x8D8F, RED_INTEGER: 0x8D94, RGB_INTEGER: 0x8D98, RGBA_INTEGER: 0x8D99,
    SAMPLER_2D_ARRAY: 0x8DC1, SAMPLER_2D_ARRAY_SHADOW: 0x8DC4, SAMPLER_CUBE_SHADOW: 0x8DC5, UNSIGNED_INT_VEC2: 0x8DC6,
    UNSIGNED_INT_VEC3: 0x8DC7, UNSIGNED_INT_VEC4: 0x8DC8, INT_SAMPLER_2D: 0x8DCA, INT_SAMPLER_3D: 0x8DCB,
    INT_SAMPLER_CUBE: 0x8DCC, INT_SAMPLER_2D_ARRAY: 0x8DCF, UNSIGNED_INT_SAMPLER_2D: 0x8DD2, UNSIGNED_INT_SAMPLER_3D: 0x8DD3,
    UNSIGNED_INT_SAMPLER_CUBE: 0x8DD4, UNSIGNED_INT_SAMPLER_2D_ARRAY: 0x8DD7, DEPTH_COMPONENT32F: 0x8CAC, DEPTH32F_STENCIL8: 0x8CAD,
    FLOAT_32_UNSIGNED_INT_24_8_REV: 0x8DAD, FRAMEBUFFER_ATTACHMENT_COLOR_ENCODING: 0x8210, FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE: 0x8211, FRAMEBUFFER_ATTACHMENT_RED_SIZE: 0x8212,
    FRAMEBUFFER_ATTACHMENT_GREEN_SIZE: 0x8213, FRAMEBUFFER_ATTACHMENT_BLUE_SIZE: 0x8214, FRAMEBUFFER_ATTACHMENT_ALPHA_SIZE: 0x8215, FRAMEBUFFER_ATTACHMENT_DEPTH_SIZE: 0x8216,
    FRAMEBUFFER_ATTACHMENT_STENCIL_SIZE: 0x8217, FRAMEBUFFER_DEFAULT: 0x8218, UNSIGNED_INT_24_8: 0x84FA, DEPTH24_STENCIL8: 0x88F0,
    UNSIGNED_NORMALIZED: 0x8C17, DRAW_FRAMEBUFFER_BINDING: 0x8CA6, READ_FRAMEBUFFER: 0x8CA8, DRAW_FRAMEBUFFER: 0x8CA9,
    READ_FRAMEBUFFER_BINDING: 0x8CAA, RENDERBUFFER_SAMPLES: 0x8CAB, FRAMEBUFFER_ATTACHMENT_TEXTURE_LAYER: 0x8CD4, MAX_COLOR_ATTACHMENTS: 0x8CDF,
    COLOR_ATTACHMENT1: 0x8CE1, COLOR_ATTACHMENT2: 0x8CE2, COLOR_ATTACHMENT3: 0x8CE3, COLOR_ATTACHMENT4: 0x8CE4,
    COLOR_ATTACHMENT5: 0x8CE5, COLOR_ATTACHMENT6: 0x8CE6, COLOR_ATTACHMENT7: 0x8CE7, COLOR_ATTACHMENT8: 0x8CE8,
    COLOR_ATTACHMENT9: 0x8CE9, COLOR_ATTACHMENT10: 0x8CEA, COLOR_ATTACHMENT11: 0x8CEB, COLOR_ATTACHMENT12: 0x8CEC,
    COLOR_ATTACHMENT13: 0x8CED, COLOR_ATTACHMENT14: 0x8CEE, COLOR_ATTACHMENT15: 0x8CEF, FRAMEBUFFER_INCOMPLETE_MULTISAMPLE: 0x8D56,
    MAX_SAMPLES: 0x8D57, HALF_FLOAT: 0x140B, RG: 0x8227, RG_INTEGER: 0x8228,
    R8: 0x8229, RG8: 0x822B, R16F: 0x822D, R32F: 0x822E,
    RG16F: 0x822F, RG32F: 0x8230, R8I: 0x8231, R8UI: 0x8232,
    R16I: 0x8233, R16UI: 0x8234, R32I: 0x8235, R32UI: 0x8236,
    RG8I: 0x8237, RG8UI: 0x8238, RG16I: 0x8239, RG16UI: 0x823A,
    RG32I: 0x823B, RG32UI: 0x823C, VERTEX_ARRAY_BINDING: 0x85B5, R8_SNORM: 0x8F94,
    RG8_SNORM: 0x8F95, RGB8_SNORM: 0x8F96, RGBA8_SNORM: 0x8F97, SIGNED_NORMALIZED: 0x8F9C,
    COPY_READ_BUFFER: 0x8F36, COPY_WRITE_BUFFER: 0x8F37, COPY_READ_BUFFER_BINDING: 0x8F36, COPY_WRITE_BUFFER_BINDING: 0x8F37,
    UNIFORM_BUFFER: 0x8A11, UNIFORM_BUFFER_BINDING: 0x8A28, UNIFORM_BUFFER_START: 0x8A29, UNIFORM_BUFFER_SIZE: 0x8A2A,
    MAX_VERTEX_UNIFORM_BLOCKS: 0x8A2B, MAX_FRAGMENT_UNIFORM_BLOCKS: 0x8A2D, MAX_COMBINED_UNIFORM_BLOCKS: 0x8A2E, MAX_UNIFORM_BUFFER_BINDINGS: 0x8A2F,
    MAX_UNIFORM_BLOCK_SIZE: 0x8A30, MAX_COMBINED_VERTEX_UNIFORM_COMPONENTS: 0x8A31, MAX_COMBINED_FRAGMENT_UNIFORM_COMPONENTS: 0x8A33, UNIFORM_BUFFER_OFFSET_ALIGNMENT: 0x8A34,
    ACTIVE_UNIFORM_BLOCKS: 0x8A36, UNIFORM_TYPE: 0x8A37, UNIFORM_SIZE: 0x8A38, UNIFORM_BLOCK_INDEX: 0x8A3A,
    UNIFORM_OFFSET: 0x8A3B, UNIFORM_ARRAY_STRIDE: 0x8A3C, UNIFORM_MATRIX_STRIDE: 0x8A3D, UNIFORM_IS_ROW_MAJOR: 0x8A3E,
    UNIFORM_BLOCK_BINDING: 0x8A3F, UNIFORM_BLOCK_DATA_SIZE: 0x8A40, UNIFORM_BLOCK_ACTIVE_UNIFORMS: 0x8A42, UNIFORM_BLOCK_ACTIVE_UNIFORM_INDICES: 0x8A43,
    UNIFORM_BLOCK_REFERENCED_BY_VERTEX_SHADER: 0x8A44, UNIFORM_BLOCK_REFERENCED_BY_FRAGMENT_SHADER: 0x8A46, INVALID_INDEX: 0xFFFFFFFF, MAX_VERTEX_OUTPUT_COMPONENTS: 0x9122,
    MAX_FRAGMENT_INPUT_COMPONENTS: 0x9125, MAX_SERVER_WAIT_TIMEOUT: 0x9111, OBJECT_TYPE: 0x9112, SYNC_CONDITION: 0x9113,
    SYNC_STATUS: 0x9114, SYNC_FLAGS: 0x9115, SYNC_FENCE: 0x9116, SYNC_GPU_COMMANDS_COMPLETE: 0x9117,
    UNSIGNALED: 0x9118, SIGNALED: 0x9119, ALREADY_SIGNALED: 0x911A, TIMEOUT_EXPIRED: 0x911B,
    CONDITION_SATISFIED: 0x911C, WAIT_FAILED: 0x911D, SYNC_FLUSH_COMMANDS_BIT: 0x00000001, VERTEX_ATTRIB_ARRAY_DIVISOR: 0x88FE,
    ANY_SAMPLES_PASSED: 0x8C2F, ANY_SAMPLES_PASSED_CONSERVATIVE: 0x8D6A, SAMPLER_BINDING: 0x8919, RGB10_A2UI: 0x906F,
    INT_2_10_10_10_REV: 0x8D9F, TRANSFORM_FEEDBACK: 0x8E22, TRANSFORM_FEEDBACK_PAUSED: 0x8E23, TRANSFORM_FEEDBACK_ACTIVE: 0x8E24,
    TRANSFORM_FEEDBACK_BINDING: 0x8E25, TEXTURE_IMMUTABLE_FORMAT: 0x912F, MAX_ELEMENT_INDEX: 0x8D6B, TEXTURE_IMMUTABLE_LEVELS: 0x82DF,
    TIMEOUT_IGNORED: -1, MAX_CLIENT_WAIT_TIMEOUT_WEBGL: 0x9247,
  };
  const GL_CONSTS = O.assign({}, GL1_CONSTS, GL2_ONLY_CONSTS);
  const GL1_OPS = {
    getContextAttributes: 0, isContextLost: 0, getSupportedExtensions: 0, getExtension: 1, drawingBufferStorage: 3, activeTexture: 1,
    attachShader: 2, bindAttribLocation: 3, bindBuffer: 2, bindFramebuffer: 2, bindRenderbuffer: 2, bindTexture: 2,
    blendColor: 4, blendEquation: 1, blendEquationSeparate: 2, blendFunc: 2, blendFuncSeparate: 4, checkFramebufferStatus: 1,
    clear: 1, clearColor: 4, clearDepth: 1, clearStencil: 1, colorMask: 4, compileShader: 1,
    copyTexImage2D: 8, copyTexSubImage2D: 8, createBuffer: 0, createFramebuffer: 0, createProgram: 0, createRenderbuffer: 0,
    createShader: 1, createTexture: 0, cullFace: 1, deleteBuffer: 1, deleteFramebuffer: 1, deleteProgram: 1,
    deleteRenderbuffer: 1, deleteShader: 1, deleteTexture: 1, depthFunc: 1, depthMask: 1, depthRange: 2,
    detachShader: 2, disable: 1, disableVertexAttribArray: 1, drawArrays: 3, drawElements: 4, enable: 1,
    enableVertexAttribArray: 1, finish: 0, flush: 0, framebufferRenderbuffer: 4, framebufferTexture2D: 5, frontFace: 1,
    generateMipmap: 1, getActiveAttrib: 2, getActiveUniform: 2, getAttachedShaders: 1, getAttribLocation: 2, getBufferParameter: 2,
    getParameter: 1, getError: 0, getFramebufferAttachmentParameter: 3, getProgramParameter: 2, getProgramInfoLog: 1, getRenderbufferParameter: 2,
    getShaderParameter: 2, getShaderPrecisionFormat: 2, getShaderInfoLog: 1, getShaderSource: 1, getTexParameter: 2, getUniform: 2,
    getUniformLocation: 2, getVertexAttrib: 2, getVertexAttribOffset: 2, hint: 2, isBuffer: 1, isEnabled: 1,
    isFramebuffer: 1, isProgram: 1, isRenderbuffer: 1, isShader: 1, isTexture: 1, lineWidth: 1,
    linkProgram: 1, pixelStorei: 2, polygonOffset: 2, renderbufferStorage: 4, sampleCoverage: 2, scissor: 4,
    shaderSource: 2, stencilFunc: 3, stencilFuncSeparate: 4, stencilMask: 1, stencilMaskSeparate: 2, stencilOp: 3,
    stencilOpSeparate: 4, texParameterf: 3, texParameteri: 3, uniform1f: 2, uniform2f: 3, uniform3f: 4,
    uniform4f: 5, uniform1i: 2, uniform2i: 3, uniform3i: 4, uniform4i: 5, useProgram: 1,
    validateProgram: 1, vertexAttrib1f: 2, vertexAttrib2f: 3, vertexAttrib3f: 4, vertexAttrib4f: 5, vertexAttrib1fv: 2,
    vertexAttrib2fv: 2, vertexAttrib3fv: 2, vertexAttrib4fv: 2, vertexAttribPointer: 6, viewport: 4, bufferData: 3,
    bufferSubData: 3, compressedTexImage2D: 7, compressedTexSubImage2D: 8, readPixels: 7, texImage2D: 6, texSubImage2D: 7,
    uniform1fv: 2, uniform2fv: 2, uniform3fv: 2, uniform4fv: 2, uniform1iv: 2, uniform2iv: 2,
    uniform3iv: 2, uniform4iv: 2, uniformMatrix2fv: 3, uniformMatrix3fv: 3, uniformMatrix4fv: 3,
  };
  const GL2_ONLY_OPS = {
    copyBufferSubData: 5, getBufferSubData: 3, blitFramebuffer: 10, framebufferTextureLayer: 5, invalidateFramebuffer: 2, invalidateSubFramebuffer: 6,
    readBuffer: 1, getInternalformatParameter: 3, renderbufferStorageMultisample: 5, texStorage2D: 5, texStorage3D: 6, texImage3D: 10,
    texSubImage3D: 11, copyTexSubImage3D: 9, compressedTexImage3D: 8, compressedTexSubImage3D: 10, getFragDataLocation: 2, uniform1ui: 2,
    uniform2ui: 3, uniform3ui: 4, uniform4ui: 5, uniform1uiv: 2, uniform2uiv: 2, uniform3uiv: 2,
    uniform4uiv: 2, uniformMatrix3x2fv: 3, uniformMatrix4x2fv: 3, uniformMatrix2x3fv: 3, uniformMatrix4x3fv: 3, uniformMatrix2x4fv: 3,
    uniformMatrix3x4fv: 3, vertexAttribI4i: 5, vertexAttribI4iv: 2, vertexAttribI4ui: 5, vertexAttribI4uiv: 2, vertexAttribIPointer: 5,
    vertexAttribDivisor: 2, drawArraysInstanced: 4, drawElementsInstanced: 5, drawRangeElements: 6, drawBuffers: 1, clearBufferfv: 3,
    clearBufferiv: 3, clearBufferuiv: 3, clearBufferfi: 4, createQuery: 0, deleteQuery: 1, isQuery: 1,
    beginQuery: 2, endQuery: 1, getQuery: 2, getQueryParameter: 2, createSampler: 0, deleteSampler: 1,
    isSampler: 1, bindSampler: 2, samplerParameteri: 3, samplerParameterf: 3, getSamplerParameter: 2, fenceSync: 2,
    isSync: 1, deleteSync: 1, clientWaitSync: 3, waitSync: 3, getSyncParameter: 2, createTransformFeedback: 0,
    deleteTransformFeedback: 1, isTransformFeedback: 1, bindTransformFeedback: 2, beginTransformFeedback: 1, endTransformFeedback: 0, transformFeedbackVaryings: 3,
    getTransformFeedbackVarying: 2, pauseTransformFeedback: 0, resumeTransformFeedback: 0, bindBufferBase: 3, bindBufferRange: 5, getIndexedParameter: 2,
    getUniformIndices: 2, getActiveUniforms: 3, getUniformBlockIndex: 2, getActiveUniformBlockParameter: 3, getActiveUniformBlockName: 2, uniformBlockBinding: 3,
    createVertexArray: 0, deleteVertexArray: 1, isVertexArray: 1, bindVertexArray: 1,
  };
  const S3TC_EXT = {
    COMPRESSED_RGB_S3TC_DXT1_EXT: 0x83F0,
    COMPRESSED_RGBA_S3TC_DXT1_EXT: 0x83F1,
    COMPRESSED_RGBA_S3TC_DXT3_EXT: 0x83F2,
    COMPRESSED_RGBA_S3TC_DXT5_EXT: 0x83F3,
  };
  const S3TC_FORMATS = new SetC(O.values(S3TC_EXT));
  const GLSL_TYPES = {
    float: GL_CONSTS.FLOAT, vec2: GL_CONSTS.FLOAT_VEC2, vec3: GL_CONSTS.FLOAT_VEC3, vec4: GL_CONSTS.FLOAT_VEC4,
    int: GL_CONSTS.INT, ivec2: GL_CONSTS.INT_VEC2, ivec3: GL_CONSTS.INT_VEC3, ivec4: GL_CONSTS.INT_VEC4,
    uint: GL_CONSTS.UNSIGNED_INT, bool: GL_CONSTS.BOOL,
    mat2: GL_CONSTS.FLOAT_MAT2, mat3: GL_CONSTS.FLOAT_MAT3, mat4: GL_CONSTS.FLOAT_MAT4,
    sampler2D: GL_CONSTS.SAMPLER_2D, samplerCube: GL_CONSTS.SAMPLER_CUBE,
  };
  const isTexImageSource = (v) => {
    if (!v || typeof v !== 'object') return false;
    const G = globalThis;
    if (G.ImageData && v instanceof G.ImageData) return true;
    if (G.HTMLCanvasElement && v instanceof G.HTMLCanvasElement) return true;
    if (G.HTMLImageElement && v instanceof G.HTMLImageElement) return true;
    if (G.HTMLVideoElement && v instanceof G.HTMLVideoElement) return true;
    if (G.ImageBitmap && v instanceof G.ImageBitmap) return true;
    if (G.OffscreenCanvas && v instanceof G.OffscreenCanvas) return true;
    if (G.VideoFrame && v instanceof G.VideoFrame) return true;
    return false;
  };
  const isClosedVideoFrame = (v) => !!(globalThis.VideoFrame && v instanceof globalThis.VideoFrame && (v.format === null || v.displayWidth === 0 || v.displayHeight === 0));
  const boundTexFor = (st, target) => {
    if (target === GL_CONSTS.TEXTURE_3D) return st.boundTex3D;
    if (target === GL_CONSTS.TEXTURE_2D_ARRAY) return st.boundTex2DArray;
    if (target === GL_CONSTS.TEXTURE_CUBE_MAP) return st.boundTexCube;
    return st.boundTex2D;
  };
  const ensureDefaultFb = (st) => {
    const c = st.canvas;
    const w = (c && c.width) || 300;
    const h = (c && c.height) || 150;
    if (!st.defaultRgba || st.defaultW !== w || st.defaultH !== h) {
      st.defaultW = w;
      st.defaultH = h;
      st.defaultRgba = new Uint8Array(w * h * 4);
    }
    return st.defaultRgba;
  };
  const drawTexViaScratch = (src, w, h) => {
    if (w <= 0 || h <= 0) return null;
    let scratch = null;
    if (typeof globalThis.OffscreenCanvas === 'function') {
      scratch = new globalThis.OffscreenCanvas(w, h);
    } else if (globalThis.document && typeof globalThis.document.createElement === 'function') {
      scratch = globalThis.document.createElement('canvas');
      scratch.width = w;
      scratch.height = h;
    }
    if (!scratch) return null;
    const ctx2d = scratch.getContext('2d');
    if (!ctx2d || typeof ctx2d.drawImage !== 'function' || typeof ctx2d.getImageData !== 'function') return null;
    ctx2d.drawImage(src, 0, 0, w, h);
    return ctx2d.getImageData(0, 0, w, h).data;
  };
  const uploadTexSource = (st, tex, src, reqW, reqH, isSub = false, xoff = 0, yoff = 0) => {
    if (!tex || !src) return;
    let imgData = null;
    let w = 0, h = 0;
    const G = globalThis;
    if (G.VideoFrame && src instanceof G.VideoFrame) {
      if (isClosedVideoFrame(src)) { st.error = GL_CONSTS.INVALID_OPERATION; return; }
      w = reqW || src.displayWidth || 0;
      h = reqH || src.displayHeight || 0;
      imgData = drawTexViaScratch(src, w, h);
    } else if (G.HTMLCanvasElement && src instanceof G.HTMLCanvasElement) {
      const ctx2d = src.getContext('2d');
      w = reqW || src.width || 0;
      h = reqH || src.height || 0;
      if (ctx2d && typeof ctx2d.getImageData === 'function' && w > 0 && h > 0) {
        imgData = ctx2d.getImageData(0, 0, w, h).data;
      } else {
        imgData = drawTexViaScratch(src, w, h);
      }
    } else if (G.HTMLImageElement && src instanceof G.HTMLImageElement) {
      if (!src.complete) return;
      w = reqW || src.naturalWidth || 0;
      h = reqH || src.naturalHeight || 0;
      imgData = drawTexViaScratch(src, w, h);
    } else if (G.HTMLVideoElement && src instanceof G.HTMLVideoElement) {
      w = reqW || src.videoWidth || 0;
      h = reqH || src.videoHeight || 0;
      imgData = drawTexViaScratch(src, w, h);
    } else if ((G.ImageBitmap && src instanceof G.ImageBitmap) || (G.OffscreenCanvas && src instanceof G.OffscreenCanvas)) {
      w = reqW || src.width || 0;
      h = reqH || src.height || 0;
      imgData = drawTexViaScratch(src, w, h);
    } else if (G.ImageData && src instanceof G.ImageData) {
      w = reqW || src.width || 0;
      h = reqH || src.height || 0;
      if (w > 0 && h > 0 && src.data) imgData = src.data;
    }
    if (!imgData || w <= 0 || h <= 0) return;
    if (isSub && tex._info.rgba && tex._info.width > 0 && tex._info.height > 0) {
      const tw = tex._info.width;
      const th = tex._info.height;
      const dst = tex._info.rgba;
      for (let y = 0; y < h; y++) {
        const dy = yoff + y;
        if (dy < 0 || dy >= th) continue;
        const srcY = st.unpackFlipY ? (h - 1 - y) : y;
        for (let x = 0; x < w; x++) {
          const dx = xoff + x;
          if (dx < 0 || dx >= tw) continue;
          const si = (srcY * w + x) * 4;
          const di = (dy * tw + dx) * 4;
          dst[di] = imgData[si]; dst[di + 1] = imgData[si + 1]; dst[di + 2] = imgData[si + 2]; dst[di + 3] = imgData[si + 3];
        }
      }
      return;
    }
    const out = new Uint8Array(w * h * 4);
    for (let y = 0; y < h; y++) {
      const srcY = st.unpackFlipY ? (h - 1 - y) : y;
      out.set(imgData.subarray(srcY * w * 4, (srcY + 1) * w * 4), y * w * 4);
    }
    tex._info.width = w;
    tex._info.height = h;
    tex._info.rgba = out;
  };

  const initGlContext = (ctx, canvas, isV2, opts) => {
    const a = (opts && typeof opts === 'object') ? opts : {};
    glContexts.set(ctx, {
      canvas, isV2, lost: false, error: 0, boundFb: null, readFb: null, boundTex: null,
      boundTex2D: null, boundTex3D: null, boundTex2DArray: null, boundTexCube: null,
      boundBuf: null, boundRb: null, program: null,
      drawingBufferColorSpace: 'srgb', unpackColorSpace: 'srgb', toneMappingMode: 'standard',
      stencilWriteMask: 0xffffffff >>> 0, stencilBackWriteMask: 0xffffffff >>> 0,
      stencilValueMask: 0xffffffff >>> 0, stencilBackValueMask: 0xffffffff >>> 0,
      stencilFunc: GL_CONSTS.ALWAYS, stencilBackFunc: GL_CONSTS.ALWAYS,
      stencilRef: 0, stencilBackRef: 0,
      stencilFail: GL_CONSTS.KEEP, stencilZFail: GL_CONSTS.KEEP, stencilZPass: GL_CONSTS.KEEP,
      stencilBackFail: GL_CONSTS.KEEP, stencilBackZFail: GL_CONSTS.KEEP, stencilBackZPass: GL_CONSTS.KEEP,
      clearColor: [0, 0, 0, 0], clearDepth: 1.0, clearStencil: 0,
      colorMask: [true, true, true, true], defaultRgba: null, defaultW: 0, defaultH: 0,
      depthTest: false, stencilTest: false, scissorTest: false, scissorBox: null, depthFunc: GL_CONSTS.LESS, depthMask: true,
      unpackAlignment: 4, packAlignment: 4, unpackFlipY: false, unpackPremultiplyAlpha: false,
      enabledExts: new SetC(), vertexAttribs: new MapC(),
      attrs: {
        alpha: a.alpha === undefined ? true : !!a.alpha,
        antialias: a.antialias === undefined ? true : !!a.antialias,
        depth: a.depth === undefined ? true : !!a.depth,
        stencil: a.stencil === undefined ? false : !!a.stencil,
        premultipliedAlpha: a.premultipliedAlpha === undefined ? true : !!a.premultipliedAlpha,
        preserveDrawingBuffer: a.preserveDrawingBuffer === undefined ? false : !!a.preserveDrawingBuffer,
        powerPreference: a.powerPreference || 'default',
        failIfMajorPerformanceCaveat: !!a.failIfMajorPerformanceCaveat,
        desynchronized: !!a.desynchronized,
        xrCompatible: !!a.xrCompatible && native.xrSpatialTrackingAllowed(),
      },
    });
  };
  class WebGLRenderingContextBase {
    get canvas() { return glOf(this).canvas; }
    get drawingBufferWidth() { const c = glOf(this).canvas; return (c && c.width) || 300; }
    get drawingBufferHeight() { const c = glOf(this).canvas; return (c && c.height) || 150; }
    get drawingBufferFormat() { glOf(this); return GL_CONSTS.RGBA8; }
    get drawingBufferColorSpace() { return glOf(this).drawingBufferColorSpace; }
    set drawingBufferColorSpace(v) {
      const st = glOf(this);
      if (v === 'srgb' || v === 'display-p3') st.drawingBufferColorSpace = v;
    }
    get unpackColorSpace() { return glOf(this).unpackColorSpace; }
    set unpackColorSpace(v) {
      const st = glOf(this);
      if (v === 'srgb' || v === 'display-p3') st.unpackColorSpace = v;
    }
    drawingBufferToneMapping() {
      const options = arguments[0];
      const st = glOf(this);
      if (options === undefined) return { mode: st.toneMappingMode };
      if (options === null || typeof options !== 'object') {
        throw new TypeErrorC("Failed to execute 'drawingBufferToneMapping': parameter 1 is not of type 'WebGLToneMappingOptions'.");
      }
      const mode = options.mode === undefined ? 'standard' : options.mode;
      if (mode !== 'standard' && mode !== 'extended') {
        throw new TypeErrorC(`Failed to execute 'drawingBufferToneMapping': The provided value '${mode}' is not a valid enum value.`);
      }
      st.toneMappingMode = mode;
      return { mode };
    }
    getContextAttributes() {
      const st = glContexts.get(this);
      return st.lost ? null : O.assign({}, st.attrs);
    }
    isContextLost() { return glContexts.get(this).lost; }
    makeXRCompatible() {
      const st = glContexts.get(this);
      if (!st) return PromiseC.reject(new TypeErrorC("Failed to execute 'makeXRCompatible' on 'WebGLRenderingContext': Illegal invocation"));
      if (!native.xrSpatialTrackingAllowed()) {
        return PromiseC.reject(dom("XR spatial tracking is not allowed in this document.", 'SecurityError'));
      }
      if (st.lost) return PromiseC.reject(dom('WebGL context is lost.', 'InvalidStateError'));
      if (!xrSystemState.device || !xrSystemState.device.connected) {
        return PromiseC.reject(dom('No XR device available.', 'InvalidStateError'));
      }
      st.attrs.xrCompatible = true;
      return PromiseC.resolve();
    }
    getError() {
      const st = glContexts.get(this);
      const e = st.error;
      st.error = 0;
      return e;
    }
    getExtension(name) {
      const st = glContexts.get(this);
      if (name === 'WEBGL_lose_context') {
        return {
          loseContext() {
            st.lost = true;
            if (st.canvas && st.canvas.dispatchEvent) {
              task(() => {
                const ev = new EventC('webglcontextlost', { cancelable: true });
                st.canvas.dispatchEvent(ev);
              });
            }
          },
          restoreContext() {
            st.lost = false;
            if (st.canvas && st.canvas.dispatchEvent) {
              task(() => {
                const ev = new EventC('webglcontextrestored');
                st.canvas.dispatchEvent(ev);
              });
            }
          },
        };
      }
      if (name === 'WEBGL_compressed_texture_s3tc') {
        st.enabledExts.add(name);
        return O.assign({}, S3TC_EXT);
      }
      if (name === 'OCULUS_multiview' || name === 'OVR_multiview2') return {};
      return null;
    }
    getSupportedExtensions() { return ['WEBGL_lose_context', 'WEBGL_compressed_texture_s3tc', 'OVR_multiview2']; }
    getParameter(pname) {
      const st = glContexts.get(this);
      if (pname === GL_CONSTS.FRAMEBUFFER_BINDING) return st.boundFb;
      if (pname === GL_CONSTS.RENDERBUFFER_BINDING) return st.boundRb;
      if (pname === GL_CONSTS.TEXTURE_BINDING_2D) return st.boundTex2D;
      if (pname === GL_CONSTS.TEXTURE_BINDING_3D) return st.boundTex3D;
      if (pname === GL_CONSTS.TEXTURE_BINDING_2D_ARRAY) return st.boundTex2DArray;
      if (pname === GL_CONSTS.CURRENT_PROGRAM) return st.program;
      if (pname === GL_CONSTS.MAX_TEXTURE_SIZE) return 4096;
      if (pname === GL_CONSTS.MAX_3D_TEXTURE_SIZE) return 2048;
      if (pname === GL_CONSTS.MAX_ARRAY_TEXTURE_LAYERS) return 2048;
      if (pname === GL_CONSTS.MAX_VIEWPORT_DIMS) return new Int32Array([4096, 4096]);
      if (pname === GL_CONSTS.VIEWPORT || pname === GL_CONSTS.SCISSOR_BOX) return new Int32Array([0, 0, this.drawingBufferWidth, this.drawingBufferHeight]);
      if (pname === GL_CONSTS.RED_BITS || pname === GL_CONSTS.GREEN_BITS || pname === GL_CONSTS.BLUE_BITS) return 8;
      if (pname === GL_CONSTS.ALPHA_BITS) return st.attrs.alpha ? 8 : 0;
      if (pname === GL_CONSTS.DEPTH_BITS) return st.attrs.depth ? 24 : 0;
      if (pname === GL_CONSTS.STENCIL_BITS) return st.attrs.stencil ? 8 : 0;
      if (pname === GL_CONSTS.STENCIL_WRITEMASK) return st.stencilWriteMask;
      if (pname === GL_CONSTS.STENCIL_BACK_WRITEMASK) return st.stencilBackWriteMask;
      if (pname === GL_CONSTS.STENCIL_VALUE_MASK) return st.stencilValueMask;
      if (pname === GL_CONSTS.STENCIL_BACK_VALUE_MASK) return st.stencilBackValueMask;
      if (pname === GL_CONSTS.UNPACK_ALIGNMENT) return st.unpackAlignment;
      if (pname === GL_CONSTS.PACK_ALIGNMENT) return st.packAlignment;
      if (pname === GL_CONSTS.UNPACK_FLIP_Y_WEBGL) return st.unpackFlipY;
      if (pname === GL_CONSTS.UNPACK_PREMULTIPLY_ALPHA_WEBGL) return st.unpackPremultiplyAlpha;
      if (pname === GL_CONSTS.COMPRESSED_TEXTURE_FORMATS) {
        return st.enabledExts.has('WEBGL_compressed_texture_s3tc') ? new Uint32Array(O.values(S3TC_EXT)) : new Uint32Array(0);
      }
      if (pname === GL_CONSTS.IMPLEMENTATION_COLOR_READ_FORMAT) return GL_CONSTS.RGBA;
      if (pname === GL_CONSTS.IMPLEMENTATION_COLOR_READ_TYPE) return GL_CONSTS.UNSIGNED_BYTE;
      if (pname === GL_CONSTS.VENDOR) return 'Pyro';
      if (pname === GL_CONSTS.RENDERER) return 'Pyro WebGL';
      if (pname === GL_CONSTS.VERSION) return st.isV2 ? 'WebGL 2.0' : 'WebGL 1.0';
      if (pname === GL_CONSTS.SHADING_LANGUAGE_VERSION) return st.isV2 ? 'WebGL GLSL ES 3.00' : 'WebGL GLSL ES 1.00';
      return 0;
    }
    createFramebuffer() { return new WebGLFramebuffer(token); }
    deleteFramebuffer(fb) {
      const st = glContexts.get(this);
      if (fb && glFramebuffers.get(fb)?.opaque) { st.error = GL_CONSTS.INVALID_OPERATION; return; }
      if (fb && st.boundFb === fb) st.boundFb = null;
    }
    bindFramebuffer(target, fb) {
      const st = glContexts.get(this);
      const v = fb || null;
      if (target === GL_CONSTS.READ_FRAMEBUFFER) {
        st.readFb = v;
      } else if (target === GL_CONSTS.DRAW_FRAMEBUFFER) {
        st.boundFb = v;
      } else {
        st.boundFb = v;
        st.readFb = v;
      }
    }
    checkFramebufferStatus() {
      const st = glContexts.get(this);
      if (st.boundFb) {
        const fi = glFramebuffers.get(st.boundFb);
        if (fi && fi.opaque && fi.session) {
          const ss = sessions.get(fi.session);
          if (!ss || !ss.inAnimFrame) return GL_CONSTS.FRAMEBUFFER_UNSUPPORTED;
        }
      }
      return GL_CONSTS.FRAMEBUFFER_COMPLETE;
    }
    framebufferTexture2D(target, attachment, textarget, texture, level) {
      const st = glContexts.get(this);
      const fi = st.boundFb ? glFramebuffers.get(st.boundFb) : null;
      if (fi?.opaque) { st.error = GL_CONSTS.INVALID_OPERATION; return; }
      if (fi) fi.attachments.set(attachment, texture || null);
    }
    framebufferRenderbuffer(target, attachment, renderbuffertarget, renderbuffer) {
      const st = glContexts.get(this);
      const fi = st.boundFb ? glFramebuffers.get(st.boundFb) : null;
      if (fi?.opaque) { st.error = GL_CONSTS.INVALID_OPERATION; return; }
      if (fi) fi.attachments.set(attachment, renderbuffer || null);
    }
    createTexture() { return new WebGLTexture(token); }
    deleteTexture() {}
    bindTexture(target, tex) {
      const st = glContexts.get(this);
      const t = tex || null;
      st.boundTex = t;
      if (target === GL_CONSTS.TEXTURE_2D) st.boundTex2D = t;
      else if (target === GL_CONSTS.TEXTURE_3D) st.boundTex3D = t;
      else if (target === GL_CONSTS.TEXTURE_2D_ARRAY) st.boundTex2DArray = t;
      else if (target === GL_CONSTS.TEXTURE_CUBE_MAP) st.boundTexCube = t;
    }
    activeTexture() {}
    texParameteri() {}
    texParameterf() {}
    texImage2D(...args) {
      const st = glContexts.get(this);
      if (args.length === 6) {
        const [target, level, _internalformat, _format, type, source] = args;
        if (!isTexImageSource(source)) throw new TypeErrorC("Failed to execute 'texImage2D': parameter 6 is not of type 'TexImageSource'.");
        if (isClosedVideoFrame(source)) { st.error = GL_CONSTS.INVALID_OPERATION; return; }
        if ((st.isV2 && type === 0x8D61) || (!st.isV2 && type === 0x140B)) { st.error = GL_CONSTS.INVALID_ENUM; return; }
        const tex = boundTexFor(st, target);
        if (tex) { tex._info.levels.set(level, { compressed: false }); uploadTexSource(st, tex, source, 0, 0, false, 0, 0); }
        return;
      }
      if (args.length >= 9) {
        const [target, level, internalformat, width, height, _border, _format, type, pixels] = args;
        if ((st.isV2 && type === 0x8D61) || (!st.isV2 && type === 0x140B)) { st.error = GL_CONSTS.INVALID_ENUM; return; }
        if (isClosedVideoFrame(pixels)) { st.error = GL_CONSTS.INVALID_OPERATION; return; }
        const tex = boundTexFor(st, target);
        if (tex) {
          tex._info.levels.set(level, { width, height, compressed: false });
          if (level === 0) tex._info.effectiveFormat = internalformat;
          if (isTexImageSource(pixels)) {
            uploadTexSource(st, tex, pixels, width, height, false, 0, 0);
          } else if (level === 0 && width > 0 && height > 0) {
            tex._info.width = width | 0;
            tex._info.height = height | 0;
            tex._info.rgba = new Uint8Array((width | 0) * (height | 0) * 4);
            if (pixels && ArrayBuffer.isView(pixels) && pixels.byteLength >= tex._info.rgba.length) {
              tex._info.rgba.set(new Uint8Array(pixels.buffer, pixels.byteOffset, tex._info.rgba.length));
            }
          }
        }
      }
    }
    copyTexImage2D(target, level, internalformat, x, y, width, height, border) {
      const st = glOf(this);
      const tex = boundTexFor(st, target);
      if (!tex) { st.error = GL_CONSTS.INVALID_OPERATION; return; }
      const w = width | 0, h = height | 0;
      if (w < 0 || h < 0) { st.error = GL_CONSTS.INVALID_VALUE; return; }
      let srcRgba = null, srcW = 0, srcH = 0, srcFmt = GL_CONSTS.RGBA8;
      if (st.readFb) {
        const fi = glFramebuffers.get(st.readFb);
        const att = fi && !fi.opaque ? fi.attachments.get(GL_CONSTS.COLOR_ATTACHMENT0) : null;
        if (att instanceof WebGLTexture && att._info.rgba) {
          srcRgba = att._info.rgba;
          srcW = att._info.width | 0;
          srcH = att._info.height | 0;
          srcFmt = att._info.effectiveFormat || GL_CONSTS.RGBA8;
        }
      } else {
        srcRgba = ensureDefaultFb(st);
        srcW = st.defaultW | 0;
        srcH = st.defaultH | 0;
      }
      const isUnsized = internalformat === GL_CONSTS.RGBA || internalformat === GL_CONSTS.RGB
        || internalformat === GL_CONSTS.LUMINANCE_ALPHA || internalformat === GL_CONSTS.LUMINANCE || internalformat === GL_CONSTS.ALPHA;
      if (!isUnsized) {
        if (internalformat === GL_CONSTS.RGBA8 && srcFmt !== GL_CONSTS.RGBA8) { st.error = GL_CONSTS.INVALID_OPERATION; return; }
        if (internalformat === GL_CONSTS.RGBA4 && srcFmt !== GL_CONSTS.RGBA4) { st.error = GL_CONSTS.INVALID_OPERATION; return; }
        if (internalformat === GL_CONSTS.RGB8 && srcFmt !== GL_CONSTS.RGB8 && srcFmt !== GL_CONSTS.RGBA8) { st.error = GL_CONSTS.INVALID_OPERATION; return; }
      }
      const eff = isUnsized
        ? (internalformat === GL_CONSTS.RGB ? (srcFmt === GL_CONSTS.RGBA8 || srcFmt === GL_CONSTS.RGB8 ? GL_CONSTS.RGB8 : srcFmt) : srcFmt)
        : internalformat;
      tex._info.levels.set(level, { width: w, height: h, compressed: false });
      if (level === 0) {
        tex._info.effectiveFormat = eff;
        tex._info.width = w;
        tex._info.height = h;
        tex._info.rgba = new Uint8Array(w * h * 4);
        if (srcRgba && srcW > 0 && srcH > 0) {
          for (let row = 0; row < h; row++) {
            const sy = (y | 0) + row;
            if (sy < 0 || sy >= srcH) continue;
            for (let col = 0; col < w; col++) {
              const sx = (x | 0) + col;
              if (sx < 0 || sx >= srcW) continue;
              const si = (sy * srcW + sx) * 4;
              const di = (row * w + col) * 4;
              tex._info.rgba[di] = srcRgba[si];
              tex._info.rgba[di + 1] = srcRgba[si + 1];
              tex._info.rgba[di + 2] = srcRgba[si + 2];
              tex._info.rgba[di + 3] = srcRgba[si + 3];
            }
          }
        }
      }
    }
    texSubImage2D(...args) {
      const st = glContexts.get(this);
      if (args.length === 7) {
        const [target, _level, xoffset, yoffset, _format, _type, source] = args;
        if (!isTexImageSource(source)) throw new TypeErrorC("Failed to execute 'texSubImage2D': parameter 7 is not of type 'TexImageSource'.");
        if (isClosedVideoFrame(source)) { st.error = GL_CONSTS.INVALID_OPERATION; return; }
        const tex = boundTexFor(st, target);
        if (tex) uploadTexSource(st, tex, source, 0, 0, true, xoffset | 0, yoffset | 0);
      } else if (args.length >= 9) {
        const [target, level, xoffset, yoffset, width, height, _format, _type, pixels] = args;
        const tex = boundTexFor(st, target);
        if (tex && level === 0 && tex._info.rgba && pixels && ArrayBuffer.isView(pixels)) {
          const src = new Uint8Array(pixels.buffer, pixels.byteOffset, pixels.byteLength);
          const tw = tex._info.width | 0, th = tex._info.height | 0;
          const w = width | 0, h = height | 0;
          for (let row = 0; row < h; row++) {
            const dy = (yoffset | 0) + row;
            if (dy < 0 || dy >= th) continue;
            for (let col = 0; col < w; col++) {
              const dx = (xoffset | 0) + col;
              if (dx < 0 || dx >= tw) continue;
              const si = (row * w + col) * 4;
              const di = (dy * tw + dx) * 4;
              if (si + 3 < src.length) {
                tex._info.rgba[di] = src[si];
                tex._info.rgba[di + 1] = src[si + 1];
                tex._info.rgba[di + 2] = src[si + 2];
                tex._info.rgba[di + 3] = src[si + 3];
              }
            }
          }
        }
      }
    }
    compressedTexImage2D(target, level, internalformat, width, height, border, data) {
      if (arguments.length < 7) throw new TypeErrorC("Failed to execute 'compressedTexImage2D': 7 arguments required.");
      const st = glContexts.get(this);
      if (!st.enabledExts.has('WEBGL_compressed_texture_s3tc') || !S3TC_FORMATS.has(internalformat)) {
        st.error = GL_CONSTS.INVALID_ENUM;
        return;
      }
      const tex = boundTexFor(st, target);
      if (tex) tex._info.levels.set(level, { width, height, compressed: true });
    }
    compressedTexSubImage2D(target, level, xoffset, yoffset, width, height, format, data) {
      if (arguments.length < 8) throw new TypeErrorC("Failed to execute 'compressedTexSubImage2D': 8 arguments required.");
      const st = glContexts.get(this);
      if (!st.enabledExts.has('WEBGL_compressed_texture_s3tc') || !S3TC_FORMATS.has(format)) {
        st.error = GL_CONSTS.INVALID_ENUM;
        return;
      }
      const tex = boundTexFor(st, target);
      if (!tex || !tex._info.levels.has(level)) {
        st.error = GL_CONSTS.INVALID_OPERATION;
      }
    }
    generateMipmap() {}
    createRenderbuffer() { return new WebGLRenderbuffer(token); }
    deleteRenderbuffer() {}
    bindRenderbuffer(target, rb) { glContexts.get(this).boundRb = rb || null; }
    renderbufferStorage(target, internalformat, width, height) {
      const rb = glContexts.get(this).boundRb;
      if (rb instanceof WebGLRenderbuffer) {
        const w = MathC.max(0, width | 0);
        const h = MathC.max(0, height | 0);
        rb._info = { internalformat, width: w, height: h, rgba: w > 0 && h > 0 ? new Uint8Array(w * h * 4) : null };
      }
    }
    createBuffer() { return new WebGLBuffer(token); }
    deleteBuffer() {}
    bindBuffer(target, buf) { glContexts.get(this).boundBuf = buf || null; }
    bufferData(target, data) {
      const buf = glContexts.get(this).boundBuf;
      if (buf && data && typeof data.length === 'number') buf._data = new Float32ArrayC(data);
    }
    bufferSubData() {}
    createShader(type) { return new WebGLShader(token, type); }
    deleteShader() {}
    shaderSource(shader, source) { if (shader instanceof WebGLShader) shader._source = String(source); }
    compileShader() {}
    getShaderParameter(s, p) { return p === GL_CONSTS.COMPILE_STATUS ? true : 0; }
    getShaderInfoLog() { return ''; }
    createProgram() { return new WebGLProgram(token); }
    deleteProgram() {}
    attachShader(program, shader) { if (program instanceof WebGLProgram && shader instanceof WebGLShader) program._shaders.add(shader); }
    detachShader(program, shader) { if (program instanceof WebGLProgram) program._shaders.delete(shader); }
    linkProgram(program) {
      if (!(program instanceof WebGLProgram)) return;
      program._activeUniforms = [];
      program._uniformLocs.clear();
      const seen = new SetC();
      for (const sh of program._shaders) {
        const src = (sh._source || '').replace(/\/\/[^\n]*/g, '').replace(/\/\*[\s\S]*?\*\//g, '');
        const blockRe = /\buniform\s+[A-Za-z_]\w*\s*\{([^}]*)\}\s*(?:[A-Za-z_]\w*\s*)?;/g;
        let m;
        while ((m = blockRe.exec(src)) !== null) {
          const declRe = /\b([A-Za-z_]\w*)\s+([A-Za-z_]\w*)\s*(?:\[\s*(\d+)\s*\])?\s*;/g;
          let d;
          while ((d = declRe.exec(m[1])) !== null) {
            const name = d[2];
            if (seen.has(name)) continue;
            seen.add(name);
            program._activeUniforms.push({ name, size: d[3] ? +d[3] : 1, type: GLSL_TYPES[d[1]] || GL_CONSTS.FLOAT, inBlock: true });
          }
        }
        const stripped = src.replace(blockRe, '');
        const uniRe = /\buniform\s+(?:(?:lowp|mediump|highp)\s+)?([A-Za-z_]\w*)\s+([A-Za-z_]\w*)\s*(?:\[\s*(\d+)\s*\])?\s*;/g;
        while ((m = uniRe.exec(stripped)) !== null) {
          const name = m[2];
          if (seen.has(name)) continue;
          seen.add(name);
          program._activeUniforms.push({ name, size: m[3] ? +m[3] : 1, type: GLSL_TYPES[m[1]] || GL_CONSTS.FLOAT, inBlock: false });
          program._uniformLocs.set(name, new WebGLUniformLocation(token, name));
        }
      }
      program._linked = true;
    }
    useProgram(p) { glContexts.get(this).program = p || null; }
    getProgramParameter(p, pname) {
      if (pname === GL_CONSTS.LINK_STATUS) return true;
      if (pname === GL_CONSTS.ACTIVE_UNIFORMS) return (p instanceof WebGLProgram) ? p._activeUniforms.length : 0;
      return 0;
    }
    getProgramInfoLog() { return ''; }
    getActiveUniform(p, index) {
      if (!(p instanceof WebGLProgram)) return null;
      const u = p._activeUniforms[index];
      return u ? new WebGLActiveInfo(token, u.name, u.size, u.type) : null;
    }
    getAttribLocation(p, name) {
      if (!(p instanceof WebGLProgram)) return -1;
      const n = String(name);
      if (p._attribLocs.has(n)) return p._attribLocs.get(n);
      let found = false;
      for (const sh of p._shaders) {
        if (sh._type === GL_CONSTS.VERTEX_SHADER && sh._source && sh._source.includes(n)) {
          found = true;
          break;
        }
      }
      if (!found && p._shaders.size > 0) return -1;
      const loc = p._attribLocs.size;
      p._attribLocs.set(n, loc);
      return loc;
    }
    bindAttribLocation() {}
    getUniformLocation(p, name) {
      const n = String(name);
      if (p instanceof WebGLProgram && p._shaders.size > 0) {
        return p._uniformLocs.get(n) || null;
      }
      return new WebGLUniformLocation(token, n);
    }
    getUniform(p, loc) {
      if (!(p instanceof WebGLProgram) || !(loc instanceof WebGLUniformLocation)) return null;
      return p._uniformValues.get(loc._name) ?? null;
    }
    enableVertexAttribArray(index) {
      const st = glContexts.get(this);
      const a = st.vertexAttribs.get(index) || { type: GL_CONSTS.FLOAT, size: 4, stride: 0, normalized: false, enabled: false };
      a.enabled = true;
      st.vertexAttribs.set(index, a);
    }
    disableVertexAttribArray(index) {
      const st = glContexts.get(this);
      const a = st.vertexAttribs.get(index);
      if (a) a.enabled = false;
    }
    vertexAttribPointer(index, size, type, normalized, stride, offset) {
      const st = glContexts.get(this);
      const a = st.vertexAttribs.get(index) || { type: GL_CONSTS.FLOAT, size: 4, stride: 0, normalized: false, enabled: false };
      a.size = size;
      a.type = type;
      a.normalized = !!normalized;
      a.stride = stride;
      a.buffer = st.boundBuf;
      a.offset = offset | 0;
      st.vertexAttribs.set(index, a);
    }
    getVertexAttrib(index, pname) {
      const st = glContexts.get(this);
      const a = st.vertexAttribs.get(index) || { type: GL_CONSTS.FLOAT, size: 4, stride: 0, normalized: false, enabled: false };
      if (pname === GL_CONSTS.VERTEX_ATTRIB_ARRAY_TYPE) return a.type;
      if (pname === GL_CONSTS.VERTEX_ATTRIB_ARRAY_SIZE) return a.size;
      if (pname === GL_CONSTS.VERTEX_ATTRIB_ARRAY_STRIDE) return a.stride;
      if (pname === GL_CONSTS.VERTEX_ATTRIB_ARRAY_NORMALIZED) return a.normalized;
      if (pname === GL_CONSTS.VERTEX_ATTRIB_ARRAY_ENABLED) return a.enabled;
      return 0;
    }
    vertexAttrib1f() {} vertexAttrib2f() {} vertexAttrib3f() {} vertexAttrib4f() {}
    vertexAttrib1fv() {} vertexAttrib2fv() {} vertexAttrib3fv() {} vertexAttrib4fv() {}
    uniform1i(loc, x) { const p = glContexts.get(this).program; if (p && loc instanceof WebGLUniformLocation) p._uniformValues.set(loc._name, x | 0); }
    uniform1f(loc, x) { const p = glContexts.get(this).program; if (p && loc instanceof WebGLUniformLocation) p._uniformValues.set(loc._name, +x); }
    uniform2f(loc, x, y) { const p = glContexts.get(this).program; if (p && loc instanceof WebGLUniformLocation) p._uniformValues.set(loc._name, new Float32ArrayC([x, y])); }
    uniform3f(loc, x, y, z) { const p = glContexts.get(this).program; if (p && loc instanceof WebGLUniformLocation) p._uniformValues.set(loc._name, new Float32ArrayC([x, y, z])); }
    uniform4f(loc, x, y, z, w) { const p = glContexts.get(this).program; if (p && loc instanceof WebGLUniformLocation) p._uniformValues.set(loc._name, new Float32ArrayC([x, y, z, w])); }
    uniform1iv() {} uniform1fv() {} uniform2fv() {} uniform3fv() {}
    uniform4fv(loc, v) { const p = glContexts.get(this).program; if (p && loc instanceof WebGLUniformLocation && v) p._uniformValues.set(loc._name, Array.from(v)); }
    uniformMatrix2fv() {} uniformMatrix3fv() {}
    uniformMatrix4fv(loc, transpose, v) { const p = glContexts.get(this).program; if (p && loc instanceof WebGLUniformLocation && v) p._uniformValues.set(loc._name, Array.from(v)); }
    viewport() {}
    scissor(x, y, width, height) {
      glContexts.get(this).scissorBox = [x | 0, y | 0, width | 0, height | 0];
    }
    clearColor(r, g, b, a) {
      const clamp01 = (v) => { const n = +v; return n < 0 ? 0 : n > 1 ? 1 : (n === n ? n : 0); };
      glContexts.get(this).clearColor = [clamp01(r), clamp01(g), clamp01(b), clamp01(a)];
    }
    clearDepth(d) {
      const n = +d;
      glContexts.get(this).clearDepth = n < 0 ? 0 : n > 1 ? 1 : (n === n ? n : 0);
    }
    clearStencil(s) { glContexts.get(this).clearStencil = s | 0; }
    clear(mask) {
      const st = glContexts.get(this);
      if (st.boundFb) {
        const fi = glFramebuffers.get(st.boundFb);
        if (fi && fi.opaque && fi.session && !sessions.get(fi.session)?.inAnimFrame) {
          st.error = GL_CONSTS.INVALID_FRAMEBUFFER_OPERATION;
          return;
        }
        if (fi && fi.opaque) {
          const w = fi.width || 0, h = fi.height || 0, count = w * h;
          if (count > 0) {
            if (!fi.rgba || fi.rgba.length !== count * 4) fi.rgba = new Uint8Array(count * 4);
            if (!fi.stencil || fi.stencil.length !== count) fi.stencil = new Uint8Array(count);
            if (mask & GL_CONSTS.COLOR_BUFFER_BIT) {
              const dst = fi.rgba, cm = st.colorMask;
              const r = Math.round(st.clearColor[0] * 255);
              const g = Math.round(st.clearColor[1] * 255);
              const b = Math.round(st.clearColor[2] * 255);
              const a = Math.round(st.clearColor[3] * 255);
              for (let i = 0; i < dst.length; i += 4) {
                if (cm[0]) dst[i] = r;
                if (cm[1]) dst[i + 1] = g;
                if (cm[2]) dst[i + 2] = b;
                if (cm[3]) dst[i + 3] = a;
              }
            }
            if (mask & GL_CONSTS.STENCIL_BUFFER_BIT) {
              const wm = st.stencilWriteMask & 0xff, val = st.clearStencil & 0xff;
              for (let i = 0; i < fi.stencil.length; i++) fi.stencil[i] = (fi.stencil[i] & ~wm) | (val & wm);
            }
          }
        } else if (fi && !fi.opaque) {
          const colorAtt = fi.attachments.get(GL_CONSTS.COLOR_ATTACHMENT0);
          const dsAtt = fi.attachments.get(GL_CONSTS.DEPTH_STENCIL_ATTACHMENT);
          const depthAtt = fi.attachments.get(GL_CONSTS.DEPTH_ATTACHMENT) || dsAtt;
          const stencilAtt = fi.attachments.get(GL_CONSTS.STENCIL_ATTACHMENT) || dsAtt;
          const w = (colorAtt?._info?.width) || (dsAtt?._info?.width) || 0;
          const h = (colorAtt?._info?.height) || (dsAtt?._info?.height) || 0;
          const count = w * h;
          if (count > 0) {
            if (depthAtt && (!fi.depth || fi.depth.length !== count)) {
              fi.depth = new Float32ArrayC(count);
              fi.depth.fill(1.0);
            }
            if (stencilAtt && (!fi.stencil || fi.stencil.length !== count)) {
              fi.stencil = new Uint8Array(count);
            }
            if ((mask & GL_CONSTS.COLOR_BUFFER_BIT) && colorAtt?._info?.rgba) {
              const dst = colorAtt._info.rgba;
              const r = Math.round(st.clearColor[0] * 255);
              const g = Math.round(st.clearColor[1] * 255);
              const b = Math.round(st.clearColor[2] * 255);
              const a = Math.round(st.clearColor[3] * 255);
              for (let i = 0; i < dst.length; i += 4) {
                dst[i] = r; dst[i + 1] = g; dst[i + 2] = b; dst[i + 3] = a;
              }
            }
            if ((mask & GL_CONSTS.DEPTH_BUFFER_BIT) && st.depthMask && fi.depth) {
              fi.depth.fill(st.clearDepth);
            }
            if ((mask & GL_CONSTS.STENCIL_BUFFER_BIT) && fi.stencil) {
              const wm = st.stencilWriteMask & 0xff;
              const val = st.clearStencil & 0xff;
              for (let i = 0; i < fi.stencil.length; i++) {
                fi.stencil[i] = (fi.stencil[i] & ~wm) | (val & wm);
              }
            }
          }
        }
      } else {
        if (mask & GL_CONSTS.COLOR_BUFFER_BIT) {
          const dst = ensureDefaultFb(st);
          const cm = st.colorMask;
          const r = Math.round(st.clearColor[0] * 255);
          const g = Math.round(st.clearColor[1] * 255);
          const b = Math.round(st.clearColor[2] * 255);
          const a = Math.round(st.clearColor[3] * 255);
          let x0 = 0, y0 = 0, x1 = st.defaultW, y1 = st.defaultH;
          if (st.scissorTest && st.scissorBox) {
            const [sx, sy, sw, sh] = st.scissorBox;
            x0 = MathC.max(0, sx);
            x1 = MathC.min(st.defaultW, sx + MathC.max(0, sw));
            y0 = MathC.max(0, sy);
            y1 = MathC.min(st.defaultH, sy + MathC.max(0, sh));
          }
          for (let gy = y0; gy < y1; gy++) {
            const row = st.defaultH - 1 - gy;
            for (let gx = x0; gx < x1; gx++) {
              const i = (row * st.defaultW + gx) * 4;
              if (cm[0]) dst[i] = r;
              if (cm[1]) dst[i + 1] = g;
              if (cm[2]) dst[i + 2] = b;
              if (cm[3]) dst[i + 3] = a;
            }
          }
        }
        if (mask & GL_CONSTS.STENCIL_BUFFER_BIT) {
          ensureDefaultFb(st);
          const count = st.defaultW * st.defaultH;
          if (!st.defaultStencil || st.defaultStencil.length !== count) st.defaultStencil = new Uint8Array(count);
          const wm = st.stencilWriteMask & 0xff, val = st.clearStencil & 0xff;
          for (let i = 0; i < count; i++) st.defaultStencil[i] = (st.defaultStencil[i] & ~wm) | (val & wm);
        }
        if (st.canvas && native.markDrawn) native.markDrawn(st.canvas, st.defaultRgba, st.defaultW, st.defaultH);
      }
    }
    enable(cap) {
      const st = glContexts.get(this);
      if (cap === GL_CONSTS.DEPTH_TEST) st.depthTest = true;
      else if (cap === GL_CONSTS.STENCIL_TEST) st.stencilTest = true;
      else if (cap === GL_CONSTS.SCISSOR_TEST) st.scissorTest = true;
    }
    disable(cap) {
      const st = glContexts.get(this);
      if (cap === GL_CONSTS.DEPTH_TEST) st.depthTest = false;
      else if (cap === GL_CONSTS.STENCIL_TEST) st.stencilTest = false;
      else if (cap === GL_CONSTS.SCISSOR_TEST) st.scissorTest = false;
    }
    blendFunc() {}
    depthFunc(func) { glContexts.get(this).depthFunc = func; }
    depthMask(flag) { glContexts.get(this).depthMask = !!flag; }
    colorMask(r, g, b, a) { glContexts.get(this).colorMask = [!!r, !!g, !!b, !!a]; }
    cullFace() {}
    stencilMask(mask) {
      const st = glContexts.get(this);
      const m = mask >>> 0;
      st.stencilWriteMask = m;
      st.stencilBackWriteMask = m;
    }
    stencilMaskSeparate(face, mask) {
      const st = glContexts.get(this);
      const m = mask >>> 0;
      if (face === GL_CONSTS.FRONT || face === GL_CONSTS.FRONT_AND_BACK) st.stencilWriteMask = m;
      if (face === GL_CONSTS.BACK || face === GL_CONSTS.FRONT_AND_BACK) st.stencilBackWriteMask = m;
    }
    stencilFunc(func, ref, mask) {
      const st = glContexts.get(this);
      const m = mask >>> 0;
      st.stencilFunc = func; st.stencilBackFunc = func;
      st.stencilRef = ref | 0; st.stencilBackRef = ref | 0;
      st.stencilValueMask = m;
      st.stencilBackValueMask = m;
    }
    stencilFuncSeparate(face, func, ref, mask) {
      const st = glContexts.get(this);
      const m = mask >>> 0;
      if (face === GL_CONSTS.FRONT || face === GL_CONSTS.FRONT_AND_BACK) {
        st.stencilFunc = func; st.stencilRef = ref | 0; st.stencilValueMask = m;
      }
      if (face === GL_CONSTS.BACK || face === GL_CONSTS.FRONT_AND_BACK) {
        st.stencilBackFunc = func; st.stencilBackRef = ref | 0; st.stencilBackValueMask = m;
      }
    }
    stencilOp(fail, zfail, zpass) {
      const st = glContexts.get(this);
      st.stencilFail = fail; st.stencilZFail = zfail; st.stencilZPass = zpass;
      st.stencilBackFail = fail; st.stencilBackZFail = zfail; st.stencilBackZPass = zpass;
    }
    stencilOpSeparate(face, fail, zfail, zpass) {
      const st = glContexts.get(this);
      if (face === GL_CONSTS.FRONT || face === GL_CONSTS.FRONT_AND_BACK) {
        st.stencilFail = fail; st.stencilZFail = zfail; st.stencilZPass = zpass;
      }
      if (face === GL_CONSTS.BACK || face === GL_CONSTS.FRONT_AND_BACK) {
        st.stencilBackFail = fail; st.stencilBackZFail = zfail; st.stencilBackZPass = zpass;
      }
    }
    drawArrays(mode, first, count) {
      const st = glContexts.get(this);
      if (!st.boundFb && st.canvas && native.markDrawn) {
        native.markDrawn(st.canvas);
      }
      const rasterTriangles = (dst, stencil, w, h) => {
        if (!dst || w <= 0 || h <= 0 || !(st.program instanceof WebGLProgram)) return;
        const vdata = st.boundBuf && st.boundBuf._data;
        if (!vdata || vdata.length < 6) return;
        const colorU = st.program._uniformValues.get('color');
        const matU = st.program._uniformValues.get('matrix');
        const clamp255 = (v) => { const n = +v; return n < 0 ? 0 : n > 1 ? 255 : (n === n ? Math.round(n * 255) : 0); };
        const rgba = colorU && colorU.length >= 4 ? [clamp255(colorU[0]), clamp255(colorU[1]), clamp255(colorU[2]), clamp255(colorU[3])] : [255, 255, 255, 255];
        const m = matU && matU.length >= 16 ? matU : [1,0,0,0, 0,1,0,0, 0,0,1,0, 0,0,0,1];
        const tx = (x, y) => ((m[0] * x + m[4] * y + m[12]) * 0.5 + 0.5) * w;
        const ty = (x, y) => ((m[1] * x + m[5] * y + m[13]) * 0.5 + 0.5) * h;
        const cmp = (fn, a, b) => fn === GL_CONSTS.NEVER ? false : fn === GL_CONSTS.LESS ? a < b : fn === GL_CONSTS.EQUAL ? a === b : fn === GL_CONSTS.LEQUAL ? a <= b : fn === GL_CONSTS.GREATER ? a > b : fn === GL_CONSTS.NOTEQUAL ? a !== b : fn === GL_CONSTS.GEQUAL ? a >= b : true;
        const applyOp = (op, cur, ref) => op === GL_CONSTS.ZERO ? 0 : op === GL_CONSTS.REPLACE ? (ref & 0xff) : op === GL_CONSTS.INCR ? (cur < 255 ? cur + 1 : 255) : op === GL_CONSTS.DECR ? (cur > 0 ? cur - 1 : 0) : op === GL_CONSTS.INVERT ? ((~cur) & 0xff) : op === GL_CONSTS.INCR_WRAP ? ((cur + 1) & 0xff) : op === GL_CONSTS.DECR_WRAP ? ((cur - 1) & 0xff) : cur;
        const sMask = st.stencilValueMask & 0xff, sWriteMask = st.stencilWriteMask & 0xff, sRef = st.stencilRef & 0xff;
        const cm = st.colorMask;
        const startV = first | 0, numV = count === undefined ? (vdata.length / 2) | 0 : (count | 0);
        for (let vi = startV; vi + 2 < startV + numV; vi += 3) {
          const x0 = tx(vdata[vi * 2], vdata[vi * 2 + 1]), y0 = ty(vdata[vi * 2], vdata[vi * 2 + 1]);
          const x1 = tx(vdata[(vi + 1) * 2], vdata[(vi + 1) * 2 + 1]), y1 = ty(vdata[(vi + 1) * 2], vdata[(vi + 1) * 2 + 1]);
          const x2 = tx(vdata[(vi + 2) * 2], vdata[(vi + 2) * 2 + 1]), y2 = ty(vdata[(vi + 2) * 2], vdata[(vi + 2) * 2 + 1]);
          const minX = Math.max(0, Math.floor(Math.min(x0, x1, x2))), maxX = Math.min(w - 1, Math.ceil(Math.max(x0, x1, x2)));
          const minY = Math.max(0, Math.floor(Math.min(y0, y1, y2))), maxY = Math.min(h - 1, Math.ceil(Math.max(y0, y1, y2)));
          const area = (x1 - x0) * (y2 - y0) - (y1 - y0) * (x2 - x0);
          if (area === 0) continue;
          const sign = area > 0 ? 1 : -1;
          for (let py = minY; py <= maxY; py++) {
            const cy = py + 0.5;
            for (let px = minX; px <= maxX; px++) {
              const cx = px + 0.5;
              const e0 = ((x1 - x0) * (cy - y0) - (y1 - y0) * (cx - x0)) * sign;
              const e1 = ((x2 - x1) * (cy - y1) - (y2 - y1) * (cx - x1)) * sign;
              const e2 = ((x0 - x2) * (cy - y2) - (y0 - y2) * (cx - x2)) * sign;
              if (e0 < 0 || e1 < 0 || e2 < 0) continue;
              const idx = py * w + px;
              if (st.stencilTest && stencil) {
                const sPass = cmp(st.stencilFunc, sRef & sMask, stencil[idx] & sMask);
                const next = applyOp(sPass ? st.stencilZPass : st.stencilFail, stencil[idx], sRef);
                stencil[idx] = (stencil[idx] & ~sWriteMask) | (next & sWriteMask);
                if (!sPass) continue;
              }
              const o = idx * 4;
              if (cm[0]) dst[o] = rgba[0];
              if (cm[1]) dst[o + 1] = rgba[1];
              if (cm[2]) dst[o + 2] = rgba[2];
              if (cm[3]) dst[o + 3] = rgba[3];
            }
          }
        }
      };
      if (st.boundFb) {
        const fi = glFramebuffers.get(st.boundFb);
        if (fi && fi.opaque && fi.session && !sessions.get(fi.session)?.inAnimFrame) {
          st.error = GL_CONSTS.INVALID_FRAMEBUFFER_OPERATION;
          return;
        }
        if (fi && fi.opaque && mode === GL_CONSTS.TRIANGLES && (count === undefined || count > 0)) {
          const w = fi.width || 0, h = fi.height || 0, pxCount = w * h;
          if (pxCount > 0) {
            if (!fi.rgba || fi.rgba.length !== pxCount * 4) fi.rgba = new Uint8Array(pxCount * 4);
            if (!fi.stencil || fi.stencil.length !== pxCount) fi.stencil = new Uint8Array(pxCount);
            rasterTriangles(fi.rgba, fi.stencil, w, h);
          }
        } else if (fi && !fi.opaque && (count === undefined || count > 0) && st.program instanceof WebGLProgram) {
          const colorAtt = fi.attachments.get(GL_CONSTS.COLOR_ATTACHMENT0);
          if (!(colorAtt instanceof WebGLTexture) || !colorAtt._info.rgba) return;
          const dsAtt = fi.attachments.get(GL_CONSTS.DEPTH_STENCIL_ATTACHMENT);
          const depthAtt = fi.attachments.get(GL_CONSTS.DEPTH_ATTACHMENT) || dsAtt;
          const stencilAtt = fi.attachments.get(GL_CONSTS.STENCIL_ATTACHMENT) || dsAtt;
          const pixelCount = colorAtt._info.width * colorAtt._info.height;
          if (pixelCount <= 0) return;
          if (depthAtt && (!fi.depth || fi.depth.length !== pixelCount)) {
            fi.depth = new Float32ArrayC(pixelCount);
            fi.depth.fill(1.0);
          }
          if (stencilAtt && (!fi.stencil || fi.stencil.length !== pixelCount)) {
            fi.stencil = new Uint8Array(pixelCount);
          }
          let rgba = [0, 0, 0, 0];
          for (const sh of st.program._shaders) {
            if (sh._type === GL_CONSTS.FRAGMENT_SHADER && sh._source) {
              const m = sh._source.match(/gl_FragColor\s*=\s*vec4\s*\(\s*([^,]+),\s*([^,]+),\s*([^,]+),\s*([^)]+)\)/);
              if (m) {
                const c = (v) => { const n = Number(v); return n < 0 ? 0 : n > 1 ? 255 : (n === n ? Math.round(n * 255) : 0); };
                rgba = [c(m[1]), c(m[2]), c(m[3]), c(m[4])];
              }
            }
          }
          const cmp = (fn, a, b) => {
            if (fn === GL_CONSTS.NEVER) return false;
            if (fn === GL_CONSTS.LESS) return a < b;
            if (fn === GL_CONSTS.EQUAL) return a === b;
            if (fn === GL_CONSTS.LEQUAL) return a <= b;
            if (fn === GL_CONSTS.GREATER) return a > b;
            if (fn === GL_CONSTS.NOTEQUAL) return a !== b;
            if (fn === GL_CONSTS.GEQUAL) return a >= b;
            return true;
          };
          const applyOp = (op, cur, ref) => {
            if (op === GL_CONSTS.ZERO) return 0;
            if (op === GL_CONSTS.REPLACE) return ref & 0xff;
            if (op === GL_CONSTS.INCR) return cur < 255 ? cur + 1 : 255;
            if (op === GL_CONSTS.DECR) return cur > 0 ? cur - 1 : 0;
            if (op === GL_CONSTS.INVERT) return (~cur) & 0xff;
            if (op === GL_CONSTS.INCR_WRAP) return (cur + 1) & 0xff;
            if (op === GL_CONSTS.DECR_WRAP) return (cur - 1) & 0xff;
            return cur;
          };
          const dst = colorAtt._info.rgba;
          const fragDepth = 0.5;
          const sMask = st.stencilValueMask & 0xff;
          const sWriteMask = st.stencilWriteMask & 0xff;
          const sRef = st.stencilRef & 0xff;
          for (let i = 0; i < pixelCount; i++) {
            let sPass = true;
            if (st.stencilTest && fi.stencil) {
              sPass = cmp(st.stencilFunc, sRef & sMask, fi.stencil[i] & sMask);
              if (!sPass) {
                const next = applyOp(st.stencilFail, fi.stencil[i], sRef);
                fi.stencil[i] = (fi.stencil[i] & ~sWriteMask) | (next & sWriteMask);
                continue;
              }
            }
            let dPass = true;
            if (st.depthTest && fi.depth) {
              dPass = cmp(st.depthFunc, fragDepth, fi.depth[i]);
            }
            if (st.stencilTest && fi.stencil) {
              const op = dPass ? st.stencilZPass : st.stencilZFail;
              const next = applyOp(op, fi.stencil[i], sRef);
              fi.stencil[i] = (fi.stencil[i] & ~sWriteMask) | (next & sWriteMask);
            }
            if (!dPass) continue;
            if (st.depthTest && st.depthMask && fi.depth) fi.depth[i] = fragDepth;
            const o = i * 4;
            dst[o] = rgba[0]; dst[o + 1] = rgba[1]; dst[o + 2] = rgba[2]; dst[o + 3] = rgba[3];
          }
        }
      } else if ((count === undefined || count > 0) && st.program instanceof WebGLProgram) {
        let usesTex = false;
        for (const sh of st.program._shaders) {
          if (sh._type === GL_CONSTS.FRAGMENT_SHADER && sh._source && sh._source.includes('texture2D')) {
            usesTex = true;
            break;
          }
        }
        if (usesTex && st.boundTex2D && st.boundTex2D._info.rgba && st.boundTex2D._info.width > 0 && st.boundTex2D._info.height > 0) {
          const dst = ensureDefaultFb(st);
          const dw = st.defaultW, dh = st.defaultH;
          const src = st.boundTex2D._info.rgba;
          const tw = st.boundTex2D._info.width, th = st.boundTex2D._info.height;
          const cm = st.colorMask;
          let uMin = 0, vMin = 0, uMax = 1, vMax = 1;
          for (const [name, loc] of st.program._attribLocs) {
            if (!name.toLowerCase().includes('tex')) continue;
            const attr = st.vertexAttribs.get(loc);
            const tdata = attr && attr.enabled && attr.buffer && attr.buffer._data;
            if (tdata && tdata.length >= 2) {
              uMin = Infinity; vMin = Infinity; uMax = -Infinity; vMax = -Infinity;
              for (let i = 0; i + 1 < tdata.length; i += 2) {
                const u = tdata[i], v = tdata[i + 1];
                if (u < uMin) uMin = u;
                if (u > uMax) uMax = u;
                if (v < vMin) vMin = v;
                if (v > vMax) vMax = v;
              }
              break;
            }
          }
          const uSpan = uMax - uMin, vSpan = vMax - vMin;
          const samples = (uSpan * tw > dw || vSpan * th > dh) ? 4 : 1;
          for (let y = 0; y < dh; y++) {
            const v0 = vMin + (y / dh) * vSpan, v1 = vMin + ((y + 1) / dh) * vSpan;
            for (let x = 0; x < dw; x++) {
              const u0 = uMin + (x / dw) * uSpan, u1 = uMin + ((x + 1) / dw) * uSpan;
              const di = (y * dw + x) * 4;
              let r = 0, g = 0, b = 0, a = 0;
              for (let sy = 0; sy < samples; sy++) {
                const v = v0 + ((sy + 0.5) / samples) * (v1 - v0);
                const fy = Math.max(0, Math.min(th - 1, v * th - 0.5));
                const y0 = Math.floor(fy), y1 = Math.min(th - 1, y0 + 1), wy = fy - y0;
                for (let sx = 0; sx < samples; sx++) {
                  const u = u0 + ((sx + 0.5) / samples) * (u1 - u0);
                  const fx = Math.max(0, Math.min(tw - 1, u * tw - 0.5));
                  const x0 = Math.floor(fx), x1 = Math.min(tw - 1, x0 + 1), wx = fx - x0;
                  const i00 = (y0 * tw + x0) * 4, i10 = (y0 * tw + x1) * 4;
                  const i01 = (y1 * tw + x0) * 4, i11 = (y1 * tw + x1) * 4;
                  r += (src[i00] * (1 - wx) + src[i10] * wx) * (1 - wy) + (src[i01] * (1 - wx) + src[i11] * wx) * wy;
                  g += (src[i00 + 1] * (1 - wx) + src[i10 + 1] * wx) * (1 - wy) + (src[i01 + 1] * (1 - wx) + src[i11 + 1] * wx) * wy;
                  b += (src[i00 + 2] * (1 - wx) + src[i10 + 2] * wx) * (1 - wy) + (src[i01 + 2] * (1 - wx) + src[i11 + 2] * wx) * wy;
                  a += (src[i00 + 3] * (1 - wx) + src[i10 + 3] * wx) * (1 - wy) + (src[i01 + 3] * (1 - wx) + src[i11 + 3] * wx) * wy;
                }
              }
              const n = samples * samples;
              if (cm[0]) dst[di] = Math.round(r / n);
              if (cm[1]) dst[di + 1] = Math.round(g / n);
              if (cm[2]) dst[di + 2] = Math.round(b / n);
              if (cm[3]) dst[di + 3] = Math.round(a / n);
            }
          }
        } else if (!usesTex && mode === GL_CONSTS.TRIANGLES) {
          const dst = ensureDefaultFb(st);
          const dw = st.defaultW, dh = st.defaultH, pxCount = dw * dh;
          if (pxCount > 0) {
            if (!st.defaultStencil || st.defaultStencil.length !== pxCount) st.defaultStencil = new Uint8Array(pxCount);
            rasterTriangles(dst, st.defaultStencil, dw, dh);
          }
        }
        if (st.canvas && native.markDrawn) native.markDrawn(st.canvas, st.defaultRgba, st.defaultW, st.defaultH);
      }
    }
    getShaderPrecisionFormat(shadertype, precisiontype) {
      glOf(this);
      return new WebGLShaderPrecisionFormat(token, 127, 127, 23);
    }
    drawElements(mode, count, type, offset) { this.drawArrays(mode, 0, count); }
    finish() {} flush() {}
    pixelStorei(pname, param) {
      const st = glContexts.get(this);
      if (pname === GL_CONSTS.UNPACK_ALIGNMENT) st.unpackAlignment = param | 0;
      else if (pname === GL_CONSTS.PACK_ALIGNMENT) st.packAlignment = param | 0;
      else if (pname === GL_CONSTS.UNPACK_FLIP_Y_WEBGL) st.unpackFlipY = !!param;
      else if (pname === GL_CONSTS.UNPACK_PREMULTIPLY_ALPHA_WEBGL) st.unpackPremultiplyAlpha = !!param;
    }
    readPixels(x, y, width, height, format, type, pixels) {
      const st = glContexts.get(this);
      const copyRect = (src, tw, th) => {
        if (!src || !pixels || !pixels.length) return;
        for (let row = 0; row < height; row++) {
          const sy = y + row;
          if (sy < 0 || sy >= th) continue;
          for (let col = 0; col < width; col++) {
            const sx = x + col;
            if (sx < 0 || sx >= tw) continue;
            const si = (sy * tw + sx) * 4;
            const di = (row * width + col) * 4;
            if (di + 3 < pixels.length) {
              pixels[di] = src[si];
              pixels[di + 1] = src[si + 1];
              pixels[di + 2] = src[si + 2];
              pixels[di + 3] = src[si + 3];
            }
          }
        }
      };
      if (st.boundFb) {
        const fi = glFramebuffers.get(st.boundFb);
        if (fi && fi.opaque) {
          if (fi.session && !sessions.get(fi.session)?.inAnimFrame) {
            st.error = GL_CONSTS.INVALID_FRAMEBUFFER_OPERATION;
            return;
          }
          if (fi.rgba) copyRect(fi.rgba, fi.width, fi.height);
        } else if (fi && !fi.opaque) {
          const colorAtt = fi.attachments.get(GL_CONSTS.COLOR_ATTACHMENT0);
          if (!colorAtt) {
            st.error = GL_CONSTS.INVALID_OPERATION;
            return;
          }
          if (colorAtt instanceof WebGLTexture && colorAtt._info.rgba) {
            copyRect(colorAtt._info.rgba, colorAtt._info.width, colorAtt._info.height);
          }
        }
      } else {
        const src = ensureDefaultFb(st);
        copyRect(src, st.defaultW, st.defaultH);
      }
    }
    getFramebufferAttachmentParameter(target, attachment, pname) {
      const st = glContexts.get(this);
      const fi = st.boundFb ? glFramebuffers.get(st.boundFb) : null;
      if (fi?.opaque) {
        if (!st.isV2) { st.error = GL_CONSTS.INVALID_OPERATION; return null; }
        return 0;
      }
      return 0;
    }
  }

  const copyProtoMembers = (srcProto, dstProto) => {
    for (const k of O.getOwnPropertyNames(srcProto)) {
      if (k === 'constructor' || O.prototype.hasOwnProperty.call(dstProto, k)) continue;
      const desc = O.getOwnPropertyDescriptor(srcProto, k);
      if (desc && (desc.get || desc.set)) {
        const origGet = desc.get;
        const origSet = desc.set;
        if (origGet) {
          desc.get = function() { return origGet.call(this); };
          O.defineProperty(desc.get, 'name', { value: origGet.name, configurable: true });
        }
        if (origSet) {
          desc.set = function(v) { return origSet.call(this, v); };
          O.defineProperty(desc.set, 'name', { value: origSet.name, configurable: true });
        }
      }
      O.defineProperty(dstProto, k, desc);
    }
  };
  const installGlInterface = (ctor, name, consts, ops) => {
    for (const [k, v] of O.entries(consts)) {
      const desc = { value: v, writable: false, enumerable: true, configurable: false };
      O.defineProperty(ctor, k, desc);
      O.defineProperty(ctor.prototype, k, desc);
    }
    for (const [op, minArgs] of O.entries(ops)) {
      const existing = ctor.prototype[op];
      const fn = function() {
        glOf(this);
        if (arguments.length < minArgs) {
          throw new TypeErrorC(`Failed to execute '${op}' on '${name}': ${minArgs} argument${minArgs === 1 ? '' : 's'} required, but only ${arguments.length} present.`);
        }
        if (typeof existing === 'function') return existing.apply(this, arguments);
        return undefined;
      };
      O.defineProperty(fn, 'length', { value: minArgs, configurable: true });
      O.defineProperty(fn, 'name', { value: op, configurable: true });
      O.defineProperty(ctor.prototype, op, { value: fn, writable: true, enumerable: true, configurable: true });
    }
    idl(ctor, name, true);
  };

  class WebGLRenderingContext {
    constructor() {
      if (arguments[0] !== token) throw illegal('WebGLRenderingContext');
      initGlContext(this, arguments[1], false, arguments[2]);
    }
  }
  copyProtoMembers(WebGLRenderingContextBase.prototype, WebGLRenderingContext.prototype);
  installGlInterface(WebGLRenderingContext, 'WebGLRenderingContext', GL1_CONSTS, GL1_OPS);

  class WebGL2RenderingContext {
    constructor() {
      if (arguments[0] !== token) throw illegal('WebGL2RenderingContext');
      initGlContext(this, arguments[1], true, arguments[2]);
    }
    blitFramebuffer(srcX0, srcY0, srcX1, srcY1, dstX0, dstY0, dstX1, dstY1, mask, filter) {
      const st = glContexts.get(this);
      if (!(mask & GL_CONSTS.COLOR_BUFFER_BIT)) return;
      let srcPixels = null, srcW = 0, srcH = 0;
      if (st.readFb) {
        const fi = glFramebuffers.get(st.readFb);
        const att = fi && !fi.opaque ? fi.attachments.get(GL_CONSTS.COLOR_ATTACHMENT0) : null;
        if (att?._info?.rgba) {
          srcPixels = att._info.rgba;
          srcW = att._info.width | 0;
          srcH = att._info.height | 0;
        }
      } else {
        srcPixels = ensureDefaultFb(st);
        srcW = st.defaultW | 0;
        srcH = st.defaultH | 0;
      }
      if (!srcPixels || srcW <= 0 || srcH <= 0) return;
      let dstPixels = null, dstW = 0, dstH = 0, isDefault = false;
      if (st.boundFb) {
        const fi = glFramebuffers.get(st.boundFb);
        const att = fi && !fi.opaque ? fi.attachments.get(GL_CONSTS.COLOR_ATTACHMENT0) : null;
        if (att?._info?.rgba) {
          dstPixels = att._info.rgba;
          dstW = att._info.width | 0;
          dstH = att._info.height | 0;
        }
      } else {
        dstPixels = ensureDefaultFb(st);
        dstW = st.defaultW | 0;
        dstH = st.defaultH | 0;
        isDefault = true;
      }
      if (!dstPixels || dstW <= 0 || dstH <= 0) return;
      const sx0 = srcX0 | 0, sy0 = srcY0 | 0, sx1 = srcX1 | 0, sy1 = srcY1 | 0;
      const dx0 = dstX0 | 0, dy0 = dstY0 | 0, dx1 = dstX1 | 0, dy1 = dstY1 | 0;
      const dw = dx1 - dx0, dh = dy1 - dy0;
      if (dw === 0 || dh === 0) return;
      const sw = sx1 - sx0, sh = sy1 - sy0;
      const xStep = dw > 0 ? 1 : -1, yStep = dh > 0 ? 1 : -1;
      for (let dy = dy0; dy !== dy1; dy += yStep) {
        if (dy < 0 || dy >= dstH) continue;
        const sy = MathC.floor(sy0 + ((dy - dy0 + 0.5 * yStep) / dh) * sh);
        if (sy < 0 || sy >= srcH) continue;
        // Default framebuffer is top-down (canvas row 0 = top), GL y=0 is bottom.
        const srcRow = st.readFb ? sy : (srcH - 1 - sy);
        const dstRow = isDefault ? (dstH - 1 - dy) : dy;
        for (let dx = dx0; dx !== dx1; dx += xStep) {
          if (dx < 0 || dx >= dstW) continue;
          const sx = MathC.floor(sx0 + ((dx - dx0 + 0.5 * xStep) / dw) * sw);
          if (sx < 0 || sx >= srcW) continue;
          const si = (srcRow * srcW + sx) * 4;
          const di = (dstRow * dstW + dx) * 4;
          dstPixels[di] = srcPixels[si];
          dstPixels[di + 1] = srcPixels[si + 1];
          dstPixels[di + 2] = srcPixels[si + 2];
          dstPixels[di + 3] = srcPixels[si + 3];
        }
      }
      if (isDefault && st.canvas && native.markDrawn) native.markDrawn(st.canvas, st.defaultRgba, st.defaultW, st.defaultH);
    }
    framebufferTextureLayer() {}
    texStorage2D() {}
    texStorage3D() {}
    texImage3D(target, level, internalformat, width, height, depth, border, format, type, srcData) {
      const st = glContexts.get(this);
      if (type === 0x8D61) { st.error = GL_CONSTS.INVALID_ENUM; return; }
      if (level < 0 || width < 0 || height < 0 || depth < 0) { st.error = GL_CONSTS.INVALID_VALUE; return; }
      if (target === GL_CONSTS.TEXTURE_2D_ARRAY) {
        if (level > 12 || width > (4096 >> level) || height > (4096 >> level) || depth > 2048) {
          st.error = GL_CONSTS.INVALID_VALUE;
          return;
        }
      } else if (target === GL_CONSTS.TEXTURE_3D) {
        if (level > 11 || width > (2048 >> level) || height > (2048 >> level) || depth > (2048 >> level)) {
          st.error = GL_CONSTS.INVALID_VALUE;
          return;
        }
      }
    }
    texSubImage3D() {}
    vertexAttribI4i() {} vertexAttribI4iv() {} vertexAttribI4ui() {} vertexAttribI4uiv() {}
    drawBuffers() {}
    clearBufferfv(buffer, drawbuffer, values, srcOffset = 0) {
      const st = glContexts.get(this);
      if (buffer !== GL2_ONLY_CONSTS.COLOR || (drawbuffer | 0) !== 0 || !values) return;
      const off = srcOffset | 0;
      const clampByte = (v) => MathC.round(MathC.max(0, MathC.min(1, +v || 0)) * 255);
      const r = clampByte(values[off]);
      const g = clampByte(values[off + 1]);
      const b = clampByte(values[off + 2]);
      const a = clampByte(values[off + 3]);
      if (st.boundFb) {
        const fi = glFramebuffers.get(st.boundFb);
        const colorAtt = fi && !fi.opaque ? fi.attachments.get(GL_CONSTS.COLOR_ATTACHMENT0) : null;
        if (colorAtt?._info?.rgba) {
          const dst = colorAtt._info.rgba;
          for (let i = 0; i < dst.length; i += 4) {
            dst[i] = r; dst[i + 1] = g; dst[i + 2] = b; dst[i + 3] = a;
          }
        }
      } else {
        const dst = ensureDefaultFb(st);
        const cm = st.colorMask;
        for (let i = 0; i < dst.length; i += 4) {
          if (cm[0]) dst[i] = r;
          if (cm[1]) dst[i + 1] = g;
          if (cm[2]) dst[i + 2] = b;
          if (cm[3]) dst[i + 3] = a;
        }
        if (st.canvas && native.markDrawn) native.markDrawn(st.canvas, st.defaultRgba, st.defaultW, st.defaultH);
      }
    }
    clearBufferiv() {}
    clearBufferuiv() {}
    clearBufferfi() {}
    createQuery() { return new WebGLQuery(token); }
    createSampler() { return new WebGLSampler(token); }
    fenceSync() { return new WebGLSync(token); }
    createTransformFeedback() { return new WebGLTransformFeedback(token); }
    createVertexArray() { return new WebGLVertexArrayObject(token); }
  }
  copyProtoMembers(WebGLRenderingContextBase.prototype, WebGL2RenderingContext.prototype);
  installGlInterface(WebGL2RenderingContext, 'WebGL2RenderingContext', GL_CONSTS, O.assign({}, GL1_OPS, GL2_ONLY_OPS));

  const createWebGLContext = (canvas, isV2, opts) => {
    return isV2 ? new WebGL2RenderingContext(token, canvas, opts) : new WebGLRenderingContext(token, canvas, opts);
  };
  const transferWebGLPixels = (gl) => {
    const st = glContexts.get(gl);
    if (!st) return null;
    const w = (st.canvas && st.canvas.width) || st.defaultW || 300;
    const h = (st.canvas && st.canvas.height) || st.defaultH || 150;
    if (!st.defaultRgba || st.defaultW !== w || st.defaultH !== h) return null;
    const copy = new Uint8Array(st.defaultRgba);
    st.defaultRgba.fill(0);
    if (st.canvas && native.markDrawn) native.markDrawn(st.canvas, st.defaultRgba, st.defaultW, st.defaultH);
    return copy;
  };

  // ---- Layers & WebGLBinding ------------------------------------------------------------------
  class XRLayer extends EventTargetC {
    constructor(t) {
      if (t !== token) throw illegal('XRLayer');
      super();
      ownTag(this, new.target);
    }
  }
  idl(XRLayer, 'XRLayer');

  const webglLayers = new WeakMapC();
  class XRWebGLLayer extends XRLayer {
    constructor(session, context, layerInit = {}) {
      if (arguments.length < 2) throw new TypeErrorC("Failed to construct 'XRWebGLLayer': 2 arguments required.");
      const ss = sessions.get(session);
      if (!ss) throw new TypeErrorC("Failed to construct 'XRWebGLLayer': parameter 1 is not of type 'XRSession'.");
      const gl = glContexts.get(context);
      if (!gl) throw new TypeErrorC("Failed to construct 'XRWebGLLayer': parameter 2 is not of type 'XRWebGLRenderingContext'.");
      if (ss.ended) throw dom("Failed to construct 'XRWebGLLayer': session has ended.", 'InvalidStateError');
      if (gl.lost) throw dom("Failed to construct 'XRWebGLLayer': WebGL context is lost.", 'InvalidStateError');
      if (ss.mode !== 'inline' && !gl.attrs.xrCompatible) {
        throw dom("Failed to construct 'XRWebGLLayer': WebGL context is not XR compatible.", 'InvalidStateError');
      }
      super(token);
      const init = (layerInit && typeof layerInit === 'object') ? layerInit : {};
      const scale = init.framebufferScaleFactor === undefined ? 1.0 : MathC.max(0.2, MathC.min(2.0, +init.framebufferScaleFactor));
      const isInline = ss.mode === 'inline';
      const w = isInline ? ((gl.canvas && gl.canvas.width) || 300) : MathC.round(1024 * scale);
      const h = isInline ? ((gl.canvas && gl.canvas.height) || 150) : MathC.round(512 * scale);
      const fb = isInline ? null : new WebGLFramebuffer(token, { opaque: true, session, width: w, height: h });
      webglLayers.set(this, {
        session, context,
        antialias: init.antialias === undefined ? true : !!init.antialias,
        ignoreDepthValues: init.ignoreDepthValues === undefined ? false : !!init.ignoreDepthValues,
        fixedFoveation: 0,
        framebuffer: fb, framebufferWidth: w, framebufferHeight: h,
      });
    }
    get antialias() { return slot(webglLayers, this).antialias; }
    get ignoreDepthValues() { return slot(webglLayers, this).ignoreDepthValues; }
    get fixedFoveation() { return slot(webglLayers, this).fixedFoveation; }
    set fixedFoveation(v) { slot(webglLayers, this).fixedFoveation = MathC.max(0, MathC.min(1, +v || 0)); }
    get framebuffer() { return slot(webglLayers, this).framebuffer; }
    get framebufferWidth() { return slot(webglLayers, this).framebufferWidth; }
    get framebufferHeight() { return slot(webglLayers, this).framebufferHeight; }
    getViewport(view) {
      const st = slot(webglLayers, this);
      if (arguments.length < 1) throw new TypeErrorC("Failed to execute 'getViewport' on 'XRWebGLLayer': 1 argument required.");
      const vst = xrViews.get(view);
      if (!vst || vst.session !== st.session) return null;
      if (vst.cachedViewportScale === undefined) {
        vst.cachedViewportScale = vst.requestedScale ?? 1.0;
      }
      const scale = vst.cachedViewportScale;
      const ss = sessions.get(st.session);
      if (ss.mode === 'inline') {
        return new XRViewport(token, 0, 0, MathC.max(1, MathC.floor(st.framebufferWidth * scale)), MathC.max(1, MathC.floor(st.framebufferHeight * scale)));
      }
      const views = vst.allViews || [view];
      const n = views.length || 1;
      const idx = MathC.max(0, vst.index || 0);
      const vw = MathC.max(1, MathC.floor((st.framebufferWidth / n) * scale));
      const vh = MathC.max(1, MathC.floor(st.framebufferHeight * scale));
      const vx = MathC.floor((st.framebufferWidth / n) * idx);
      return new XRViewport(token, vx, 0, vw, vh);
    }
    static getNativeFramebufferScaleFactor(session) {
      const ss = sessions.get(session);
      if (!ss) throw new TypeErrorC("Failed to execute 'getNativeFramebufferScaleFactor': parameter 1 is not of type 'XRSession'.");
      if (ss.ended) return 0.0;
      const scale = (ss.device && ss.device.defaultFramebufferScale_) || 0.5;
      return 1.0 / scale;
    }
  }
  idl(XRWebGLLayer, 'XRWebGLLayer');
  {
    const d = O.getOwnPropertyDescriptor(XRWebGLLayer, 'getNativeFramebufferScaleFactor');
    if (d) { d.enumerable = true; O.defineProperty(XRWebGLLayer, 'getNativeFramebufferScaleFactor', d); }
  }

  // ---- Composition Layers & SubImages ---------------------------------------------------------
  const compLayers = new WeakMapC();
  class XRCompositionLayer extends XRLayer {
    constructor(t, init = {}, extra = {}) {
      super(t);
      compLayers.set(this, O.assign({
        layout: init.layout || 'mono',
        blendTextureSourceAlpha: init.blendTextureSourceAlpha !== false,
        forceMonoPresentation: !!init.forceMonoPresentation,
        opacity: 1.0,
        mipLevels: init.mipLevels || 1,
        quality: 'default',
        needsRedraw: true,
        destroyed: false,
        handlers: O.create(null),
      }, extra));
    }
    get layout() { return slot(compLayers, this).layout; }
    get blendTextureSourceAlpha() { return slot(compLayers, this).blendTextureSourceAlpha; }
    set blendTextureSourceAlpha(v) { slot(compLayers, this).blendTextureSourceAlpha = !!v; }
    get forceMonoPresentation() { return slot(compLayers, this).forceMonoPresentation; }
    set forceMonoPresentation(v) { slot(compLayers, this).forceMonoPresentation = !!v; }
    get opacity() { return slot(compLayers, this).opacity; }
    set opacity(v) { slot(compLayers, this).opacity = +v; }
    get mipLevels() { return slot(compLayers, this).mipLevels; }
    get quality() { return slot(compLayers, this).quality; }
    set quality(v) { slot(compLayers, this).quality = String(v); }
    get needsRedraw() { return slot(compLayers, this).needsRedraw; }
    destroy() { slot(compLayers, this).destroyed = true; }
  }
  idl(XRCompositionLayer, 'XRCompositionLayer');

  class XRProjectionLayer extends XRCompositionLayer {
    constructor(t, init = {}) {
      super(t, init, {
        textureWidth: init.textureWidth || 512,
        textureHeight: init.textureHeight || 512,
        textureArrayLength: init.textureArrayLength || 1,
        ignoreDepthValues: !!init.ignoreDepthValues,
        fixedFoveation: 0,
        deltaPose: null,
      });
    }
    get textureWidth() { return slot(compLayers, this).textureWidth; }
    get textureHeight() { return slot(compLayers, this).textureHeight; }
    get textureArrayLength() { return slot(compLayers, this).textureArrayLength; }
    get ignoreDepthValues() { return slot(compLayers, this).ignoreDepthValues; }
    get fixedFoveation() { return slot(compLayers, this).fixedFoveation; }
    set fixedFoveation(v) { slot(compLayers, this).fixedFoveation = MathC.max(0, MathC.min(1, +v || 0)); }
    get deltaPose() { return slot(compLayers, this).deltaPose; }
    set deltaPose(v) { slot(compLayers, this).deltaPose = v || null; }
  }
  idl(XRProjectionLayer, 'XRProjectionLayer');

  class XRQuadLayer extends XRCompositionLayer {
    constructor(t, init = {}) {
      super(t, init, {
        space: init.space || null,
        transform: init.transform || new XRRigidTransform(),
        width: init.width === undefined ? 1.0 : +init.width,
        height: init.height === undefined ? 1.0 : +init.height,
      });
    }
    get space() { return slot(compLayers, this).space; }
    set space(v) { slot(compLayers, this).space = v; }
    get transform() { return slot(compLayers, this).transform; }
    set transform(v) { slot(compLayers, this).transform = v; }
    get width() { return slot(compLayers, this).width; }
    set width(v) { slot(compLayers, this).width = +v; }
    get height() { return slot(compLayers, this).height; }
    set height(v) { slot(compLayers, this).height = +v; }
  }
  handler(XRQuadLayer, 'redraw', (o) => compLayers.get(o));
  idl(XRQuadLayer, 'XRQuadLayer');

  class XRCylinderLayer extends XRCompositionLayer {
    constructor(t, init = {}) {
      super(t, init, {
        space: init.space || null,
        transform: init.transform || new XRRigidTransform(),
        radius: init.radius === undefined ? 2.0 : MathC.max(1e-4, +init.radius || 0),
        centralAngle: init.centralAngle === undefined ? 0.78539 : MathC.min(1.9 * MathC.PI, MathC.max(1e-4, +init.centralAngle || 0)),
        aspectRatio: init.aspectRatio === undefined ? 2.0 : MathC.max(1e-4, +init.aspectRatio || 0),
      });
    }
    get space() { return slot(compLayers, this).space; }
    set space(v) { slot(compLayers, this).space = v; }
    get transform() { return slot(compLayers, this).transform; }
    set transform(v) { slot(compLayers, this).transform = v; }
    get radius() { return slot(compLayers, this).radius; }
    set radius(v) { slot(compLayers, this).radius = MathC.max(1e-4, +v || 0); }
    get centralAngle() { return slot(compLayers, this).centralAngle; }
    set centralAngle(v) { slot(compLayers, this).centralAngle = MathC.min(1.9 * MathC.PI, MathC.max(1e-4, +v || 0)); }
    get aspectRatio() { return slot(compLayers, this).aspectRatio; }
    set aspectRatio(v) { slot(compLayers, this).aspectRatio = MathC.max(1e-4, +v || 0); }
  }
  handler(XRCylinderLayer, 'redraw', (o) => compLayers.get(o));
  idl(XRCylinderLayer, 'XRCylinderLayer');

  class XREquirectLayer extends XRCompositionLayer {
    constructor(t, init = {}) {
      super(t, init, {
        space: init.space || null,
        transform: init.transform || new XRRigidTransform(),
        radius: init.radius === undefined ? 0 : MathC.max(0, +init.radius),
        centralHorizontalAngle: init.centralHorizontalAngle === undefined ? 2 * MathC.PI : MathC.max(0, MathC.min(2 * MathC.PI, +init.centralHorizontalAngle)),
        upperVerticalAngle: init.upperVerticalAngle === undefined ? MathC.PI / 2 : MathC.max(-MathC.PI / 2, MathC.min(MathC.PI / 2, +init.upperVerticalAngle)),
        lowerVerticalAngle: init.lowerVerticalAngle === undefined ? -MathC.PI / 2 : MathC.max(-MathC.PI / 2, MathC.min(MathC.PI / 2, +init.lowerVerticalAngle)),
      });
    }
    get space() { return slot(compLayers, this).space; }
    set space(v) { slot(compLayers, this).space = v; }
    get transform() { return slot(compLayers, this).transform; }
    set transform(v) { slot(compLayers, this).transform = v; }
    get radius() { return slot(compLayers, this).radius; }
    set radius(v) { slot(compLayers, this).radius = MathC.max(0, +v); }
    get centralHorizontalAngle() { return slot(compLayers, this).centralHorizontalAngle; }
    set centralHorizontalAngle(v) { slot(compLayers, this).centralHorizontalAngle = MathC.max(0, MathC.min(2 * MathC.PI, +v)); }
    get upperVerticalAngle() { return slot(compLayers, this).upperVerticalAngle; }
    set upperVerticalAngle(v) { slot(compLayers, this).upperVerticalAngle = MathC.max(-MathC.PI / 2, MathC.min(MathC.PI / 2, +v)); }
    get lowerVerticalAngle() { return slot(compLayers, this).lowerVerticalAngle; }
    set lowerVerticalAngle(v) { slot(compLayers, this).lowerVerticalAngle = MathC.max(-MathC.PI / 2, MathC.min(MathC.PI / 2, +v)); }
  }
  handler(XREquirectLayer, 'redraw', (o) => compLayers.get(o));
  idl(XREquirectLayer, 'XREquirectLayer');

  class XRCubeLayer extends XRCompositionLayer {
    constructor(t, init = {}) {
      super(t, init, {
        space: init.space || null,
        orientation: init.orientation || new DOMPointReadOnlyC(0, 0, 0, 1),
      });
    }
    get space() { return slot(compLayers, this).space; }
    set space(v) { slot(compLayers, this).space = v; }
    get orientation() { return slot(compLayers, this).orientation; }
    set orientation(v) { slot(compLayers, this).orientation = v; }
  }
  handler(XRCubeLayer, 'redraw', (o) => compLayers.get(o));
  idl(XRCubeLayer, 'XRCubeLayer');

  const subImages = new WeakMapC();
  class XRSubImage {
    constructor(t, viewport, extra = {}) {
      if (t !== token) throw illegal('XRSubImage');
      subImages.set(this, O.assign({ viewport }, extra));
    }
    get viewport() { return slot(subImages, this).viewport; }
  }
  idl(XRSubImage, 'XRSubImage');

  class XRWebGLSubImage extends XRSubImage {
    constructor(t, viewport, w, h, texType = 'texture') {
      super(t, viewport, {
        colorTexture: new WebGLTexture(token),
        depthStencilTexture: new WebGLTexture(token),
        motionVectorTexture: null,
        imageIndex: texType === 'texture-array' ? 0 : null,
        colorTextureWidth: w,
        colorTextureHeight: h,
        depthStencilTextureWidth: w,
        depthStencilTextureHeight: h,
        motionVectorTextureWidth: null,
        motionVectorTextureHeight: null,
      });
    }
    get colorTexture() { return slot(subImages, this).colorTexture; }
    get depthStencilTexture() { return slot(subImages, this).depthStencilTexture; }
    get motionVectorTexture() { return slot(subImages, this).motionVectorTexture; }
    get imageIndex() { return slot(subImages, this).imageIndex; }
    get colorTextureWidth() { return slot(subImages, this).colorTextureWidth; }
    get colorTextureHeight() { return slot(subImages, this).colorTextureHeight; }
    get depthStencilTextureWidth() { return slot(subImages, this).depthStencilTextureWidth; }
    get depthStencilTextureHeight() { return slot(subImages, this).depthStencilTextureHeight; }
    get motionVectorTextureWidth() { return slot(subImages, this).motionVectorTextureWidth; }
    get motionVectorTextureHeight() { return slot(subImages, this).motionVectorTextureHeight; }
  }
  idl(XRWebGLSubImage, 'XRWebGLSubImage');

  class XRMediaQuadLayer extends XRQuadLayer {}
  class XRMediaCylinderLayer extends XRCylinderLayer {}
  class XRMediaEquirectLayer extends XREquirectLayer {}
  const mediaBindings = new WeakMapC();
  class XRMediaBinding {
    constructor(session) {
      if (!sessions.get(session)) throw new TypeErrorC("Failed to construct 'XRMediaBinding': invalid session.");
      mediaBindings.set(this, { session });
    }
    createQuadLayer(video, init = {}) {
      slot(mediaBindings, this);
      if (arguments.length < 1) throw new TypeErrorC('video is required.');
      return new XRMediaQuadLayer(token, init);
    }
    createCylinderLayer(video, init = {}) {
      slot(mediaBindings, this);
      if (arguments.length < 1) throw new TypeErrorC('video is required.');
      const d = init || {};
      if (d.radius !== undefined && +d.radius < 0) throw new TypeErrorC('radius must be non-negative.');
      if (d.aspectRatio !== undefined && +d.aspectRatio <= 0) throw new TypeErrorC('aspectRatio must be positive.');
      if (d.centralAngle !== undefined && (+d.centralAngle < 0 || +d.centralAngle > 2 * MathC.PI)) {
        throw new TypeErrorC('centralAngle must be between 0 and 2*PI.');
      }
      return new XRMediaCylinderLayer(token, d);
    }
    createEquirectLayer(video, init = {}) {
      slot(mediaBindings, this);
      if (arguments.length < 1) throw new TypeErrorC('video is required.');
      return new XRMediaEquirectLayer(token, init);
    }
  }
  idl(XRMediaBinding, 'XRMediaBinding');

  // ---- Depth Sensing, Light Estimation, Hit Test, Anchors, Planes -----------------------------
  const depthInfos = new WeakMapC();
  class XRDepthInformation {
    constructor(t, info) {
      if (t !== token) throw illegal('XRDepthInformation');
      depthInfos.set(this, info);
    }
    get width() { return slot(depthInfos, this).width; }
    get height() { return slot(depthInfos, this).height; }
    get normDepthBufferFromNormView() { return slot(depthInfos, this).normDepthBufferFromNormView; }
    get rawValueToMeters() { return slot(depthInfos, this).rawValueToMeters; }
    get projectionMatrix() { return slot(depthInfos, this).projectionMatrix; }
    get transform() { return slot(depthInfos, this).transform; }
  }
  idl(XRDepthInformation, 'XRDepthInformation');

  class XRCPUDepthInformation extends XRDepthInformation {
    constructor(t, info) { super(t, info); }
    get data() { return slot(depthInfos, this).data; }
    getDepthInMeters(x, y) {
      const info = slot(depthInfos, this);
      if (arguments.length < 2) throw new TypeErrorC('2 arguments required.');
      const nx = +x, ny = +y;
      if (nx < 0 || nx > 1 || ny < 0 || ny > 1 || Number.isNaN(nx) || Number.isNaN(ny)) {
        throw new RangeErrorC('Normalized coordinates must be in [0, 1].');
      }
      const m = info.normDepthBufferFromNormView.matrix;
      const bx = m[0]*nx + m[4]*ny + m[12];
      const by = m[1]*nx + m[5]*ny + m[13];
      const col = MathC.min(info.width - 1, MathC.max(0, MathC.floor(bx * info.width)));
      const row = MathC.min(info.height - 1, MathC.max(0, MathC.floor(by * info.height)));
      const idx = row * info.width + col;
      const dv = new DataView(info.data);
      const raw = info.format === 'float32' ? dv.getFloat32(idx * 4, true) : dv.getUint16(idx * 2, true);
      return raw * info.rawValueToMeters;
    }
  }
  idl(XRCPUDepthInformation, 'XRCPUDepthInformation');

  class XRWebGLDepthInformation extends XRDepthInformation {
    constructor(t, info) { super(t, info); }
    get texture() { return slot(depthInfos, this).texture; }
    get textureType() { return slot(depthInfos, this).textureType || 'texture'; }
    get imageIndex() { return slot(depthInfos, this).imageIndex ?? null; }
  }
  idl(XRWebGLDepthInformation, 'XRWebGLDepthInformation');

  class XRGPUDepthInformation extends XRDepthInformation {
    constructor(t, info) { super(t, info); }
    get texture() { return slot(depthInfos, this).texture; }
    getViewDescriptor() {
      const info = slot(depthInfos, this);
      return info.viewDescriptor || { format: 'r32float', dimension: '2d' };
    }
  }
  idl(XRGPUDepthInformation, 'XRGPUDepthInformation');

  const lightProbes = new WeakMapC();
  class XRLightProbe extends EventTargetC {
    constructor(t, session, format) {
      if (t !== token) throw illegal('XRLightProbe');
      super();
      ownTag(this, new.target);
      const probeSpace = new XRSpace(token, { kind: 'light-probe', session, mat: matIdentity() });
      lightProbes.set(this, { session, format, probeSpace, handlers: O.create(null) });
    }
    get probeSpace() { const st = lightProbes.get(this); if (!st) throw new TypeErrorC('Illegal invocation'); return st.probeSpace; }
  }
  handler(XRLightProbe, 'reflectionchange', (o) => { const st = lightProbes.get(o); if (!st) throw new TypeErrorC('Illegal invocation'); return st; });
  idl(XRLightProbe, 'XRLightProbe');

  const lightEstimates = new WeakMapC();
  class XRLightEstimate {
    constructor(t, sh, dir, intensity) {
      if (t !== token) throw illegal('XRLightEstimate');
      lightEstimates.set(this, { sh, dir, intensity });
    }
    get sphericalHarmonicsCoefficients() { const st = lightEstimates.get(this); if (!st) throw new TypeErrorC('Illegal invocation'); return st.sh; }
    get primaryLightDirection() { const st = lightEstimates.get(this); if (!st) throw new TypeErrorC('Illegal invocation'); return st.dir; }
    get primaryLightIntensity() { const st = lightEstimates.get(this); if (!st) throw new TypeErrorC('Illegal invocation'); return st.intensity; }
  }
  idl(XRLightEstimate, 'XRLightEstimate');

  const xrAnchors = new WeakMapC();
  class XRAnchor {
    constructor(t, session, mat) {
      if (t !== token) throw illegal('XRAnchor');
      xrAnchors.set(this, {
        session,
        deleted: false,
        paused: false,
        mat,
        space: new XRSpace(token, { kind: 'anchor', session, anchor: this }),
        handle: null,
      });
    }
    get anchorSpace() {
      const st = slot(xrAnchors, this);
      if (st.deleted) throw dom('Anchor has been deleted.', 'InvalidStateError');
      return st.space;
    }
    requestPersistentHandle() {
      const st = xrAnchors.get(this);
      if (!st) return PromiseC.reject(new TypeErrorC('Illegal invocation'));
      if (st.deleted) return PromiseC.reject(dom('Anchor has been deleted.', 'InvalidStateError'));
      const ss = sessions.get(st.session);
      if (!ss || ss.ended) return PromiseC.reject(dom('Session has ended.', 'InvalidStateError'));
      if (!ss.enabledFeatures.has('anchors')) return PromiseC.reject(dom('anchors feature not enabled.', 'NotSupportedError'));
      if (!st.handle) {
        st.handle = 'anchor-' + (++ss.nextAnchorId) + '-' + MathC.floor(MathC.random() * 1e9);
        ss.persistentAnchors.set(st.handle, st.mat);
      }
      return PromiseC.resolve(st.handle);
    }
    delete() {
      const st = slot(xrAnchors, this);
      if (st.deleted) return;
      st.deleted = true;
      const ss = sessions.get(st.session);
      if (ss) ss.anchors.delete(this);
    }
  }
  idl(XRAnchor, 'XRAnchor');

  const anchorSets = new WeakMapC();
  class XRAnchorSet {
    constructor(t, set) { if (t !== token) throw illegal('XRAnchorSet'); anchorSets.set(this, new SetC(set)); }
    get size() { const s = anchorSets.get(this); if (!s) throw new TypeErrorC('Illegal invocation'); return s.size; }
    has(v) { const s = anchorSets.get(this); if (!s) throw new TypeErrorC('Illegal invocation'); return s.has(v); }
    keys() { const s = anchorSets.get(this); if (!s) throw new TypeErrorC('Illegal invocation'); return s.keys(); }
    values() { const s = anchorSets.get(this); if (!s) throw new TypeErrorC('Illegal invocation'); return s.values(); }
    entries() { const s = anchorSets.get(this); if (!s) throw new TypeErrorC('Illegal invocation'); return s.entries(); }
    forEach(cb, thisArg = undefined) { const s = anchorSets.get(this); if (!s) throw new TypeErrorC('Illegal invocation'); s.forEach((v) => cb.call(thisArg, v, v, this)); }
  }
  O.defineProperty(XRAnchorSet.prototype, Symbol.iterator, { value: XRAnchorSet.prototype.values, writable: true, configurable: true, enumerable: false });
  idl(XRAnchorSet, 'XRAnchorSet');

  const planesMap = new WeakMapC();
  class XRPlane {
    constructor(t, session, info) {
      if (t !== token) throw illegal('XRPlane');
      const space = new XRSpace(token, { kind: 'plane', session, plane: this });
      planesMap.set(this, { session, info, space });
      this._info = info;
    }
    get planeSpace() { const st = planesMap.get(this); if (!st) throw new TypeErrorC('Illegal invocation'); return st.space; }
    get polygon() { const st = planesMap.get(this); if (!st) throw new TypeErrorC('Illegal invocation'); return st.info.polygon; }
    get orientation() { const st = planesMap.get(this); if (!st) throw new TypeErrorC('Illegal invocation'); return st.info.orientation || null; }
    get lastChangedTime() { const st = planesMap.get(this); if (!st) throw new TypeErrorC('Illegal invocation'); return st.info.lastChangedTime || 0; }
    get semanticLabel() { const st = planesMap.get(this); if (!st) throw new TypeErrorC('Illegal invocation'); return st.info.semanticLabel || undefined; }
  }
  idl(XRPlane, 'XRPlane');

  const planeSets = new WeakMapC();
  class XRPlaneSet {
    constructor(t, set) { if (t !== token) throw illegal('XRPlaneSet'); planeSets.set(this, new SetC(set)); }
    get size() { const s = planeSets.get(this); if (!s) throw new TypeErrorC('Illegal invocation'); return s.size; }
    has(v) { const s = planeSets.get(this); if (!s) throw new TypeErrorC('Illegal invocation'); return s.has(v); }
    keys() { const s = planeSets.get(this); if (!s) throw new TypeErrorC('Illegal invocation'); return s.keys(); }
    values() { const s = planeSets.get(this); if (!s) throw new TypeErrorC('Illegal invocation'); return s.values(); }
    entries() { const s = planeSets.get(this); if (!s) throw new TypeErrorC('Illegal invocation'); return s.entries(); }
    forEach(cb, thisArg = undefined) { const s = planeSets.get(this); if (!s) throw new TypeErrorC('Illegal invocation'); s.forEach((v) => cb.call(thisArg, v, v, this)); }
  }
  O.defineProperty(XRPlaneSet.prototype, Symbol.iterator, { value: XRPlaneSet.prototype.values, writable: true, configurable: true, enumerable: false });
  idl(XRPlaneSet, 'XRPlaneSet');

  const hitTestSourcesMap = new WeakMapC();
  class XRHitTestSource {
    constructor(t, session, space, offsetRay, entityTypes) {
      if (t !== token) throw illegal('XRHitTestSource');
      this._session = session; this._space = space; this._offsetRay = offsetRay; this._entityTypes = entityTypes; this._canceled = false;
      hitTestSourcesMap.set(this, true);
    }
    cancel() {
      if (!hitTestSourcesMap.has(this)) throw new TypeErrorC('Illegal invocation');
      if (this._canceled) throw dom('HitTestSource already canceled.', 'InvalidStateError');
      this._canceled = true;
      const ss = sessions.get(this._session);
      if (ss) ss.hitTestSources.delete(this);
    }
  }
  idl(XRHitTestSource, 'XRHitTestSource');

  const transHitSourcesMap = new WeakMapC();
  class XRTransientInputHitTestSource {
    constructor(t, session, profile, offsetRay, entityTypes) {
      if (t !== token) throw illegal('XRTransientInputHitTestSource');
      this._session = session; this._profile = profile; this._offsetRay = offsetRay; this._entityTypes = entityTypes; this._canceled = false;
      transHitSourcesMap.set(this, true);
    }
    cancel() {
      if (!transHitSourcesMap.has(this)) throw new TypeErrorC('Illegal invocation');
      if (this._canceled) throw dom('TransientInputHitTestSource already canceled.', 'InvalidStateError');
      this._canceled = true;
      const ss = sessions.get(this._session);
      if (ss) ss.transientHitTestSources.delete(this);
    }
  }
  idl(XRTransientInputHitTestSource, 'XRTransientInputHitTestSource');

  const hitResultsMap = new WeakMapC();
  class XRHitTestResult {
    constructor(t, frame, hitMat) {
      if (t !== token) throw illegal('XRHitTestResult');
      this._frame = frame; this._hitMat = hitMat;
      hitResultsMap.set(this, true);
    }
    getPose(baseSpace) {
      if (!hitResultsMap.has(this)) throw new TypeErrorC('Illegal invocation');
      const f = xrFrames.get(this._frame);
      if (!f || !f.active) throw dom('XRFrame is not active.', 'InvalidStateError');
      const baseMat = resolveSpaceMatrix(f.session, baseSpace);
      if (!baseMat) return null;
      const rel = matMul(matInvRigid(baseMat), this._hitMat);
      return new XRPose(token, transformFromMat(rel), false);
    }
    createAnchor() {
      if (!hitResultsMap.has(this)) return PromiseC.reject(new TypeErrorC('Illegal invocation'));
      const f = xrFrames.get(this._frame);
      if (!f || !f.active) return PromiseC.reject(dom('XRFrame is not active.', 'InvalidStateError'));
      const ss = sessions.get(f.session);
      if (!ss.enabledFeatures.has('anchors')) return PromiseC.reject(dom('anchors feature not enabled.', 'NotSupportedError'));
      const anchor = new XRAnchor(token, f.session, this._hitMat);
      ss.anchors.add(anchor);
      return PromiseC.resolve(anchor);
    }
  }
  idl(XRHitTestResult, 'XRHitTestResult');

  const transHitResultsMap = new WeakMapC();
  class XRTransientInputHitTestResult {
    constructor(t, inputSource, results) {
      if (t !== token) throw illegal('XRTransientInputHitTestResult');
      transHitResultsMap.set(this, { inputSource, results: O.freeze(results) });
    }
    get inputSource() { const st = transHitResultsMap.get(this); if (!st) throw new TypeErrorC('Illegal invocation'); return st.inputSource; }
    get results() { const st = transHitResultsMap.get(this); if (!st) throw new TypeErrorC('Illegal invocation'); return st.results; }
  }
  idl(XRTransientInputHitTestResult, 'XRTransientInputHitTestResult');

  const domOverlayStates = new WeakMapC();
  class XRDOMOverlayState {
    constructor(t, type) { if (t !== token) throw illegal('XRDOMOverlayState'); domOverlayStates.set(this, { type }); }
    get type() { return slot(domOverlayStates, this).type; }
  }
  idl(XRDOMOverlayState, 'XRDOMOverlayState');

  // ---- XRWebGLBinding -------------------------------------------------------------------------
  const glBindings = new WeakMapC();
  class XRWebGLBinding {
    constructor(session, context) {
      const ss = sessions.get(session);
      if (!ss) throw new TypeErrorC("Failed to construct 'XRWebGLBinding': invalid session.");
      const gl = glContexts.get(context);
      if (!gl) throw new TypeErrorC("Failed to construct 'XRWebGLBinding': invalid context.");
      if (ss.ended) throw dom("Failed to construct 'XRWebGLBinding': session has ended.", 'InvalidStateError');
      if (ss.mode === 'inline') throw dom("Failed to construct 'XRWebGLBinding': inline sessions are not supported.", 'InvalidStateError');
      if (gl.lost) throw dom("Failed to construct 'XRWebGLBinding': WebGL context is lost.", 'InvalidStateError');
      if (!gl.attrs.xrCompatible) {
        throw dom("Failed to construct 'XRWebGLBinding': WebGL context is not XR compatible.", 'InvalidStateError');
      }
      glBindings.set(this, { session, context });
    }
    get nativeProjectionScaleFactor() { slot(glBindings, this); return 1.0; }
    get usesDepthValues() { slot(glBindings, this); return true; }
    _checkColorFormat(wb, d) {
      const gl = glContexts.get(wb.context);
      const WEBGL2_ONLY = [0x8058, 0x8C43, 0x8051, 0x8C41, 0x881A, 0x8814];
      if (!gl.isV2 && d.colorFormat !== undefined && WEBGL2_ONLY.includes(d.colorFormat)) {
        throw new TypeErrorC('colorFormat requires WebGL2.');
      }
      if (d.textureType === 'texture-array' && !gl.isV2) {
        throw dom("textureType 'texture-array' requires WebGL2.", 'InvalidStateError');
      }
      if (d.textureType !== 'texture-array' && d.layout === 'stereo') {
        d.layout = 'stereo-left-right';
      }
      if (d.viewPixelWidth !== undefined && (+d.viewPixelWidth <= 0 || +d.viewPixelWidth > 4096)) throw new TypeErrorC('viewPixelWidth out of range.');
      if (d.viewPixelHeight !== undefined && (+d.viewPixelHeight <= 0 || +d.viewPixelHeight > 4096)) throw new TypeErrorC('viewPixelHeight out of range.');
    }
    createProjectionLayer(init = {}) {
      const wb = slot(glBindings, this);
      const ss = sessions.get(wb.session);
      if (ss.ended) throw dom('Session has ended.', 'InvalidStateError');
      const d = O.assign({}, init || {});
      this._checkColorFormat(wb, d);
      if (d.depthFormat === 0) d.ignoreDepthValues = true;
      const sf = d.scaleFactor === undefined ? 1.0 : MathC.max(0.2, MathC.min(2.0, +d.scaleFactor));
      d.textureWidth = MathC.round(512 * sf);
      d.textureHeight = MathC.round(512 * sf);
      return new XRProjectionLayer(token, d);
    }
    createQuadLayer(init = {}) {
      const wb = slot(glBindings, this);
      const d = O.assign({}, init || {});
      if (d.layout === 'default') throw new TypeErrorC("layout 'default' is not valid for XRQuadLayer.");
      if (d.transform !== undefined && !(d.transform instanceof XRRigidTransform)) throw new TypeErrorC('transform must be an XRRigidTransform.');
      this._checkColorFormat(wb, d);
      if (!d.space || !(d.space instanceof XRSpace)) throw new TypeErrorC('space is required.');
      if (d.width !== undefined && +d.width <= 0) throw new TypeErrorC('width must be positive.');
      if (d.height !== undefined && +d.height <= 0) throw new TypeErrorC('height must be positive.');
      if (d.viewPixelWidth !== undefined && +d.viewPixelWidth <= 0) throw new TypeErrorC('viewPixelWidth must be positive.');
      if (d.viewPixelHeight !== undefined && +d.viewPixelHeight <= 0) throw new TypeErrorC('viewPixelHeight must be positive.');
      return new XRQuadLayer(token, d);
    }
    createCylinderLayer(init = {}) {
      const wb = slot(glBindings, this);
      const d = O.assign({}, init || {});
      if (d.layout === 'default') throw new TypeErrorC("layout 'default' is not valid for XRCylinderLayer.");
      if (d.transform !== undefined && !(d.transform instanceof XRRigidTransform)) throw new TypeErrorC('transform must be an XRRigidTransform.');
      this._checkColorFormat(wb, d);
      if (!d.space || !(d.space instanceof XRSpace)) throw new TypeErrorC('space is required.');
      if (d.viewPixelWidth !== undefined && +d.viewPixelWidth <= 0) throw new TypeErrorC('viewPixelWidth must be positive.');
      if (d.viewPixelHeight !== undefined && +d.viewPixelHeight <= 0) throw new TypeErrorC('viewPixelHeight must be positive.');
      if (d.radius !== undefined && +d.radius < 0) throw new TypeErrorC('radius must be non-negative.');
      if (d.aspectRatio !== undefined && +d.aspectRatio <= 0) throw new TypeErrorC('aspectRatio must be positive.');
      if (d.centralAngle !== undefined && (+d.centralAngle < 0 || +d.centralAngle > 2 * MathC.PI)) throw new TypeErrorC('centralAngle out of range.');
      return new XRCylinderLayer(token, d);
    }
    createEquirectLayer(init = {}) {
      const wb = slot(glBindings, this);
      const d = O.assign({}, init || {});
      if (d.layout === 'default') throw new TypeErrorC("layout 'default' is not valid for XREquirectLayer.");
      if (d.transform !== undefined && !(d.transform instanceof XRRigidTransform)) throw new TypeErrorC('transform must be an XRRigidTransform.');
      this._checkColorFormat(wb, d);
      if (!d.space || !(d.space instanceof XRSpace)) throw new TypeErrorC('space is required.');
      if (d.radius !== undefined && +d.radius < 0) d.radius = 0;
      if (d.viewPixelWidth !== undefined && +d.viewPixelWidth <= 0) throw new TypeErrorC('viewPixelWidth must be positive.');
      if (d.viewPixelHeight !== undefined && +d.viewPixelHeight <= 0) throw new TypeErrorC('viewPixelHeight must be positive.');
      return new XREquirectLayer(token, d);
    }
    createCubeLayer(init = {}) {
      const wb = slot(glBindings, this);
      const d = O.assign({}, init || {});
      if (d.layout === 'default' || d.layout === 'stereo') throw new TypeErrorC(`layout '${d.layout}' is not valid for XRCubeLayer.`);
      if (d.transform !== undefined && !(d.transform instanceof XRRigidTransform)) throw new TypeErrorC('transform must be an XRRigidTransform.');
      this._checkColorFormat(wb, d);
      if (!d.space || !(d.space instanceof XRSpace)) throw new TypeErrorC('space is required.');
      if (d.viewPixelWidth !== undefined && +d.viewPixelWidth <= 0) throw new TypeErrorC('viewPixelWidth must be positive.');
      if (d.viewPixelHeight !== undefined && +d.viewPixelHeight <= 0) throw new TypeErrorC('viewPixelHeight must be positive.');
      if (d.viewPixelWidth !== undefined && d.viewPixelHeight !== undefined && +d.viewPixelWidth !== +d.viewPixelHeight) {
        throw new TypeErrorC('Cube layer viewPixelWidth and viewPixelHeight must be equal.');
      }
      return new XRCubeLayer(token, d);
    }
    getSubImage(layer, frame, eye = 'none') {
      slot(glBindings, this);
      if (arguments.length < 2) throw new TypeErrorC('2 arguments required.');
      const f = xrFrames.get(frame);
      if (!f || !f.active) throw dom('XRFrame is not active.', 'InvalidStateError');
      const w = layer.textureWidth || 512, h = layer.textureHeight || 512;
      return new XRWebGLSubImage(token, new XRViewport(token, 0, 0, w, h), w, h);
    }
    getViewSubImage(layer, view) {
      slot(glBindings, this);
      if (arguments.length < 2) throw new TypeErrorC('2 arguments required.');
      const vst = xrViews.get(view);
      if (vst && vst.cachedViewportScale === undefined) {
        vst.cachedViewportScale = vst.requestedScale ?? 1.0;
      }
      const scale = vst ? vst.cachedViewportScale : 1.0;
      const w = MathC.max(1, MathC.floor((layer.textureWidth || 512) * scale));
      const h = MathC.max(1, MathC.floor((layer.textureHeight || 512) * scale));
      return new XRWebGLSubImage(token, new XRViewport(token, 0, 0, w, h), w, h);
    }
    getReflectionCubeMap(lightProbe) {
      const wb = slot(glBindings, this);
      if (arguments.length < 1) throw new TypeErrorC('1 argument required.');
      const ss = sessions.get(wb.session);
      if (ss.ended) throw dom('Session has ended.', 'InvalidStateError');
      if (!ss.enabledFeatures.has('light-estimation')) throw dom('light-estimation not enabled.', 'NotSupportedError');
      return new WebGLTexture(token);
    }
    foveateBoundTexture(target, fixedFoveation) {
      slot(glBindings, this);
      if (arguments.length < 2) throw new TypeErrorC('2 arguments required.');
    }
    getDepthInformation(view) {
      const wb = slot(glBindings, this);
      if (arguments.length < 1) throw new TypeErrorC('1 argument required.');
      const ss = sessions.get(wb.session);
      const vst = xrViews.get(view);
      if (!vst || vst.session !== wb.session) throw dom('View does not belong to this session.', 'InvalidStateError');
      if (!vst.frameActive || !vst.frameAnim) throw dom('XRFrame is not an active animation frame.', 'InvalidStateError');
      if (!ss.enabledFeatures.has('depth-sensing')) throw dom('depth-sensing not enabled.', 'NotSupportedError');
      if (ss.depthUsage !== 'gpu-optimized') throw dom('Session depth usage is not gpu-optimized.', 'InvalidStateError');
      if (!ss.depthActive) return null;
      const dd = vst.depthData || (ss.device && ss.device.depthSensingData);
      if (!dd) return null;
      const projMat = (!ss.matchDepthView && dd.projectionMatrix) ? new Float32ArrayC(dd.projectionMatrix) : vst.projectionMatrix;
      const viewXform = (!ss.matchDepthView && dd.viewOffset) ? transformFromMat(matMul(vst.transform.matrix, matFromFakeTransform(dd.viewOffset))) : vst.transform;
      return new XRWebGLDepthInformation(token, {
        width: dd.width || 2, height: dd.height || 2,
        normDepthBufferFromNormView: dd.normDepthBufferFromNormView ? transformFromMat(matFromFakeTransform(dd.normDepthBufferFromNormView)) : new XRRigidTransform(),
        rawValueToMeters: dd.rawValueToMeters || 1.0,
        projectionMatrix: projMat,
        transform: viewXform,
        texture: new WebGLTexture(token),
        textureType: 'texture',
        imageIndex: null,
      });
    }
    getCameraImage(camera) {
      const wb = slot(glBindings, this);
      if (arguments.length < 1) throw new TypeErrorC('1 argument required.');
      const ss = sessions.get(wb.session);
      if (ss.ended) throw dom('Session has ended.', 'InvalidStateError');
      if (!ss.enabledFeatures.has('camera-access')) throw dom('camera-access not enabled.', 'NotSupportedError');
      return new WebGLTexture(token);
    }
  }
  idl(XRWebGLBinding, 'XRWebGLBinding');

  const gpuBindings = new WeakMapC();
  class XRGPUBinding {
    constructor(session, device) {
      if (arguments.length < 2) throw new TypeErrorC("Failed to construct 'XRGPUBinding': 2 arguments required.");
      const ss = sessions.get(session);
      if (!ss) throw new TypeErrorC("Failed to construct 'XRGPUBinding': invalid session.");
      if (!device || typeof device !== 'object') throw new TypeErrorC("Failed to construct 'XRGPUBinding': invalid device.");
      if (ss.ended) throw dom("Failed to construct 'XRGPUBinding': session has ended.", 'InvalidStateError');
      if (ss.mode === 'inline') throw dom("Failed to construct 'XRGPUBinding': inline sessions are not supported.", 'InvalidStateError');
      gpuBindings.set(this, { session, device });
    }
    get nativeProjectionScaleFactor() { slot(gpuBindings, this); return 1.0; }
    get usesDepthValues() { slot(gpuBindings, this); return true; }
    createProjectionLayer(init = {}) {
      const gb = slot(gpuBindings, this);
      const ss = sessions.get(gb.session);
      if (ss.ended) throw dom('Session has ended.', 'InvalidStateError');
      const d = O.assign({}, init || {});
      const sf = d.scaleFactor === undefined ? 1.0 : MathC.max(0.2, MathC.min(2.0, +d.scaleFactor));
      d.textureWidth = MathC.round(512 * sf);
      d.textureHeight = MathC.round(512 * sf);
      return new XRProjectionLayer(token, d);
    }
    createQuadLayer(init = {}) {
      slot(gpuBindings, this);
      const d = O.assign({}, init || {});
      if (d.layout === 'default') throw new TypeErrorC("layout 'default' is not valid for XRQuadLayer.");
      if (d.transform !== undefined && !(d.transform instanceof XRRigidTransform)) throw new TypeErrorC('transform must be an XRRigidTransform.');
      if (!d.space || !(d.space instanceof XRSpace)) throw new TypeErrorC('space is required.');
      return new XRQuadLayer(token, d);
    }
    createCylinderLayer(init = {}) {
      slot(gpuBindings, this);
      const d = O.assign({}, init || {});
      if (d.layout === 'default') throw new TypeErrorC("layout 'default' is not valid for XRCylinderLayer.");
      if (d.transform !== undefined && !(d.transform instanceof XRRigidTransform)) throw new TypeErrorC('transform must be an XRRigidTransform.');
      if (!d.space || !(d.space instanceof XRSpace)) throw new TypeErrorC('space is required.');
      return new XRCylinderLayer(token, d);
    }
    createEquirectLayer(init = {}) {
      slot(gpuBindings, this);
      const d = O.assign({}, init || {});
      if (d.layout === 'default') throw new TypeErrorC("layout 'default' is not valid for XREquirectLayer.");
      if (d.transform !== undefined && !(d.transform instanceof XRRigidTransform)) throw new TypeErrorC('transform must be an XRRigidTransform.');
      if (!d.space || !(d.space instanceof XRSpace)) throw new TypeErrorC('space is required.');
      return new XREquirectLayer(token, d);
    }
    createCubeLayer(init = {}) {
      slot(gpuBindings, this);
      const d = O.assign({}, init || {});
      if (d.layout === 'default' || d.layout === 'stereo') throw new TypeErrorC(`layout '${d.layout}' is not valid for XRCubeLayer.`);
      if (d.transform !== undefined && !(d.transform instanceof XRRigidTransform)) throw new TypeErrorC('transform must be an XRRigidTransform.');
      if (!d.space || !(d.space instanceof XRSpace)) throw new TypeErrorC('space is required.');
      return new XRCubeLayer(token, d);
    }
    getSubImage(layer, frame, eye = 'none') {
      slot(gpuBindings, this);
      if (arguments.length < 2) throw new TypeErrorC('2 arguments required.');
      const f = xrFrames.get(frame);
      if (!f || !f.active) throw dom('XRFrame is not active.', 'InvalidStateError');
      const w = layer.textureWidth || 512, h = layer.textureHeight || 512;
      return new XRWebGLSubImage(token, new XRViewport(token, 0, 0, w, h), w, h);
    }
    getViewSubImage(layer, view) {
      slot(gpuBindings, this);
      if (arguments.length < 2) throw new TypeErrorC('2 arguments required.');
      const vst = xrViews.get(view);
      const scale = vst ? (vst.cachedViewportScale ?? vst.requestedScale ?? 1.0) : 1.0;
      const w = MathC.max(1, MathC.floor((layer.textureWidth || 512) * scale));
      const h = MathC.max(1, MathC.floor((layer.textureHeight || 512) * scale));
      return new XRWebGLSubImage(token, new XRViewport(token, 0, 0, w, h), w, h);
    }
    getPreferredColorFormat() {
      slot(gpuBindings, this);
      return 'bgra8unorm';
    }
    getDepthInformation(view) {
      const gb = slot(gpuBindings, this);
      if (arguments.length < 1) throw new TypeErrorC('1 argument required.');
      const ss = sessions.get(gb.session);
      const vst = xrViews.get(view);
      if (!vst || vst.session !== gb.session) throw dom('View does not belong to this session.', 'InvalidStateError');
      if (!vst.frameActive || !vst.frameAnim) throw dom('XRFrame is not an active animation frame.', 'InvalidStateError');
      if (!ss.enabledFeatures.has('depth-sensing')) throw dom('depth-sensing not enabled.', 'NotSupportedError');
      if (ss.depthUsage !== 'gpu-optimized') throw dom('Session depth usage is not gpu-optimized.', 'InvalidStateError');
      if (!ss.depthActive) return null;
      const dd = vst.depthData || (ss.device && ss.device.depthSensingData);
      if (!dd) return null;
      const projMat = (!ss.matchDepthView && dd.projectionMatrix) ? new Float32ArrayC(dd.projectionMatrix) : vst.projectionMatrix;
      const viewXform = (!ss.matchDepthView && dd.viewOffset) ? transformFromMat(matMul(vst.transform.matrix, matFromFakeTransform(dd.viewOffset))) : vst.transform;
      return new XRGPUDepthInformation(token, {
        width: dd.width || 2, height: dd.height || 2,
        normDepthBufferFromNormView: dd.normDepthBufferFromNormView ? transformFromMat(matFromFakeTransform(dd.normDepthBufferFromNormView)) : new XRRigidTransform(),
        rawValueToMeters: dd.rawValueToMeters || 1.0,
        projectionMatrix: projMat,
        transform: viewXform,
        texture: null,
        viewDescriptor: { format: 'r32float', dimension: '2d' },
      });
    }
  }
  idl(XRGPUBinding, 'XRGPUBinding');

  // ---- Space Matrix Resolution & Ray-Triangle Intersection ------------------------------------
  const resolveSpaceMatrix = (sessionObj, spaceObj) => {
    const ss = sessions.get(sessionObj);
    const sp = spaces.get(spaceObj);
    if (!ss || !sp || sp.session !== sessionObj) return null;
    const dev = ss.device;
    let base;
    if (sp.kind === 'reference') {
      if (sp.refType === 'viewer') {
        if (!dev || dev.viewerOrigin === null) return null;
        base = dev.viewerOrigin;
      } else if (sp.refType === 'local') {
        base = matIdentity();
      } else if (sp.refType === 'local-floor' || sp.refType === 'bounded-floor') {
        if (dev && dev.floorOrigin) base = dev.floorOrigin;
        else base = matFromPosQuat(0, -1.6, 0, 0, 0, 0, 1);
      } else {
        base = matIdentity();
      }
      return sp.offset ? matMul(base, sp.offset) : base;
    }
    if (sp.kind === 'input-ray') {
      const src = sp.ctrl;
      if (!src || !src.connected || !src.pointerOrigin) return null;
      if (src.targetRayMode === 'tracked-pointer' && !src.gripOrigin) return null;
      return src.pointerOrigin;
    }
    if (sp.kind === 'input-grip') {
      const src = sp.ctrl;
      if (!src || !src.connected || !src.gripOrigin) return null;
      return src.gripOrigin;
    }
    if (sp.kind === 'joint') {
      const src = sp.ctrl;
      if (!src || !src.connected || !src.handJoints) return null;
      const j = src.handJoints.get(sp.jointName);
      return j ? j.mat : null;
    }
    if (sp.kind === 'anchor') {
      const st = xrAnchors.get(sp.anchor);
      if (!st || st.deleted || st.paused) return null;
      return st.mat;
    }
    if (sp.kind === 'plane') {
      return sp.plane._info.mat || matIdentity();
    }
    if (sp.kind === 'light-probe') {
      return sp.mat || matIdentity();
    }
    return matIdentity();
  };

  const rayTriangleIntersect = (ro, rd, v0, v1, v2) => {
    const EPS = 1e-6;
    const e1 = [v1[0]-v0[0], v1[1]-v0[1], v1[2]-v0[2]];
    const e2 = [v2[0]-v0[0], v2[1]-v0[1], v2[2]-v0[2]];
    const h = [rd[1]*e2[2]-rd[2]*e2[1], rd[2]*e2[0]-rd[0]*e2[2], rd[0]*e2[1]-rd[1]*e2[0]];
    const a = e1[0]*h[0] + e1[1]*h[1] + e1[2]*h[2];
    if (MathC.abs(a) < EPS) return null;
    const f = 1.0 / a;
    const s = [ro[0]-v0[0], ro[1]-v0[1], ro[2]-v0[2]];
    const u = f * (s[0]*h[0] + s[1]*h[1] + s[2]*h[2]);
    if (u < 0 || u > 1) return null;
    const q = [s[1]*e1[2]-s[2]*e1[1], s[2]*e1[0]-s[0]*e1[2], s[0]*e1[1]-s[1]*e1[0]];
    const v = f * (rd[0]*q[0] + rd[1]*q[1] + rd[2]*q[2]);
    if (v < 0 || u + v > 1) return null;
    const t = f * (e2[0]*q[0] + e2[1]*q[1] + e2[2]*q[2]);
    if (t <= EPS) return null;
    // Surface normal
    const nx = e1[1]*e2[2] - e1[2]*e2[1];
    const ny = e1[2]*e2[0] - e1[0]*e2[2];
    const nz = e1[0]*e2[1] - e1[1]*e2[0];
    const nl = MathC.hypot(nx, ny, nz) || 1;
    return { t, pos: [ro[0]+rd[0]*t, ro[1]+rd[1]*t, ro[2]+rd[2]*t], normal: [nx/nl, ny/nl, nz/nl] };
  };

  const computeHitTests = (frameObj, rayOrigin, rayDir, entityTypes) => {
    const f = xrFrames.get(frameObj);
    const ss = sessions.get(f.session);
    const world = ss.device && ss.device.world;
    if (!world || !world.hitTestRegions) return [];
    const allowed = new SetC(entityTypes && entityTypes.length ? entityTypes : ['plane']);
    const hits = [];
    for (const reg of world.hitTestRegions) {
      if (reg.type && !allowed.has(reg.type)) continue;
      for (const face of reg.faces || []) {
        const vs = face.vertices;
        if (!vs || vs.length < 3) continue;
        const p0 = [vs[0].x, vs[0].y, vs[0].z];
        for (let i = 1; i + 1 < vs.length; i++) {
          const p1 = [vs[i].x, vs[i].y, vs[i].z];
          const p2 = [vs[i+1].x, vs[i+1].y, vs[i+1].z];
          const h = rayTriangleIntersect(rayOrigin, rayDir, p0, p1, p2);
          if (h) hits.push(h);
        }
      }
    }
    hits.sort((a, b) => a.t - b.t);
    const dedup = [];
    for (const h of hits) {
      if (!dedup.length || MathC.abs(h.t - dedup[dedup.length - 1].t) > 1e-4) dedup.push(h);
    }
    const rLen = MathC.hypot(rayDir[0], rayDir[1], rayDir[2]) || 1;
    const toRayOrigin = [-rayDir[0] / rLen, -rayDir[1] / rLen, -rayDir[2] / rLen];
    return dedup.map((h) => {
      // Y axis is surface normal facing towards ray origin
      let ny = h.normal.slice();
      if (ny[0] * rayDir[0] + ny[1] * rayDir[1] + ny[2] * rayDir[2] > 0) {
        ny = [-ny[0], -ny[1], -ny[2]];
      }
      // Z candidate is towards ray origin; fallback to up [0,1,0], then right [1,0,0] if parallel to Y
      let zCand = toRayOrigin;
      if (MathC.abs(ny[0] * zCand[0] + ny[1] * zCand[1] + ny[2] * zCand[2]) > 0.999) {
        zCand = [0, 1, 0];
        if (MathC.abs(ny[1]) > 0.999) zCand = [1, 0, 0];
      }
      // X = normalize(cross(Y, Z_cand)), Z = normalize(cross(X, Y))
      const rx = ny[1] * zCand[2] - ny[2] * zCand[1];
      const ry = ny[2] * zCand[0] - ny[0] * zCand[2];
      const rz = ny[0] * zCand[1] - ny[1] * zCand[0];
      const rl = MathC.hypot(rx, ry, rz) || 1;
      const x = [rx / rl, ry / rl, rz / rl];
      const zx = x[1] * ny[2] - x[2] * ny[1];
      const zy = x[2] * ny[0] - x[0] * ny[2];
      const zz = x[0] * ny[1] - x[1] * ny[0];
      const zl = MathC.hypot(zx, zy, zz) || 1;
      const z = [zx / zl, zy / zl, zz / zl];
      const m = new Float32ArrayC([
        x[0], x[1], x[2], 0,
        ny[0], ny[1], ny[2], 0,
        z[0], z[1], z[2], 0,
        h.pos[0], h.pos[1], h.pos[2], 1,
      ]);
      return new XRHitTestResult(token, frameObj, m);
    });
  };

  // ---- XRFrame --------------------------------------------------------------------------------
  const xrFrames = new WeakMapC();
  class XRFrame {
    constructor(t, session, time, animFrame = true) {
      if (t !== token) throw illegal('XRFrame');
      xrFrames.set(this, { session, time, active: false, animFrame, views: [] });
    }
    get session() { return xrFrames.get(this).session; }
    get predictedDisplayTime() { return xrFrames.get(this).time; }
    get trackedAnchors() {
      const f = xrFrames.get(this);
      const ss = sessions.get(f.session);
      return new XRAnchorSet(token, ss ? ss.anchors : []);
    }
    get detectedPlanes() {
      const f = xrFrames.get(this);
      if (!f.active) throw dom("Failed to read 'detectedPlanes' on 'XRFrame': XRFrame is not active.", 'InvalidStateError');
      const ss = sessions.get(f.session);
      return new XRPlaneSet(token, ss ? ss.planes : []);
    }
    getViewerPose(referenceSpace) {
      const f = xrFrames.get(this);
      if (!f.active) throw dom("Failed to execute 'getViewerPose' on 'XRFrame': XRFrame is not active.", 'InvalidStateError');
      if (!f.animFrame) throw dom("Failed to execute 'getViewerPose' on 'XRFrame': getViewerPose may only be called in an animation frame.", 'InvalidStateError');
      if (!(referenceSpace instanceof XRReferenceSpace)) throw new TypeErrorC("Failed to execute 'getViewerPose' on 'XRFrame': parameter 1 is not of type 'XRReferenceSpace'.");
      const sp = spaces.get(referenceSpace);
      if (!sp || sp.session !== f.session) throw dom("Failed to execute 'getViewerPose' on 'XRFrame': referenceSpace does not belong to this session.", 'InvalidStateError');
      const ss = sessions.get(f.session);
      const dev = ss.device;
      if (ss.visibilityState === 'hidden') return null;
      const frameViewerOrigin = f.hasViewerOrigin ? f.viewerOrigin : (dev ? dev.viewerOrigin : null);
      if (dev && frameViewerOrigin === null && sp.refType !== 'viewer') return null;
      if (ss.mode !== 'inline' && (!dev || (frameViewerOrigin === null && sp.refType !== 'viewer'))) return null;
      let relViewer;
      if (sp.refType === 'viewer') {
        relViewer = matInvRigid(sp.offset || matIdentity());
      } else {
        const viewerMat = frameViewerOrigin ? frameViewerOrigin : matIdentity();
        const refMat = resolveSpaceMatrix(f.session, referenceSpace);
        if (!refMat) return null;
        relViewer = matMul(matInvRigid(refMat), viewerMat);
      }
      const viewerTransform = transformFromMat(relViewer);
      const rs = ss.renderState;
      const near = rs.depthNear;
      const far = rs.depthFar;
      let rawViews;
      if (ss.mode === 'inline') {
        const aspect = rs.baseLayer ? (rs.baseLayer.framebufferWidth / MathC.max(1, rs.baseLayer.framebufferHeight)) : 2.0;
        rawViews = [{
          eye: 'none',
          projectionMatrix: perspectiveInline(rs.inlineVerticalFieldOfView || (MathC.PI * 0.5), aspect, near, far),
          viewOffset: matIdentity(),
          isFirstPersonObserver: false,
        }];
      } else {
        const baseViews = (dev && dev.views && dev.views.length) ? dev.views.slice() : [
          { eye: 'left', projectionMatrix: perspectiveFromFov({ upDegrees: 45, downDegrees: 45, leftDegrees: 45, rightDegrees: 45 }, near, far), viewOffset: matFromPosQuat(-0.032, 0, 0, 0, 0, 0, 1) },
          { eye: 'right', projectionMatrix: perspectiveFromFov({ upDegrees: 45, downDegrees: 45, leftDegrees: 45, rightDegrees: 45 }, near, far), viewOffset: matFromPosQuat(0.032, 0, 0, 0, 0, 0, 1) },
        ];
        if (ss.enabledFeatures.has('secondary-views') && dev && dev.secondaryViews && dev.secondaryViews.length) {
          for (const sv of dev.secondaryViews) baseViews.push(sv);
        }
        rawViews = baseViews.map((v) => {
          const pm = v.fieldOfView ? perspectiveFromFov(v.fieldOfView, near, far) : new Float32ArrayC(v.projectionMatrix);
          const off = v.viewOffset ? matFromFakeTransform(v.viewOffset) : matIdentity();
          return { eye: v.eye || 'none', projectionMatrix: pm, viewOffset: off, isFirstPersonObserver: !!v.isFirstPersonObserver, depthData: v.depthData || null, cameraResolution: v.cameraImageInit || v.cameraResolution || v.cameraImageResolution || null };
        });
      }
      const views = [];
      for (let i = 0; i < rawViews.length; i++) {
        const rv = rawViews[i];
        const vMat = matMul(relViewer, rv.viewOffset);
        const cam = (ss.enabledFeatures.has('camera-access') && ss.mode === 'immersive-ar' && rv.cameraResolution) ? new XRCamera(token, rv.cameraResolution.width || 640, rv.cameraResolution.height || 480) : null;
        const viewObj = new XRView(token, {
          session: f.session, eye: rv.eye, projectionMatrix: rv.projectionMatrix,
          transform: transformFromMat(vMat), recommendedViewportScale: 0.75, requestedScale: ss.requestedViewportScale ?? null,
          isFirstPersonObserver: rv.isFirstPersonObserver, camera: cam,
          index: i, allViews: views, depthData: rv.depthData || null,
          frameActive: true, frameAnim: f.animFrame,
        });
        views.push(viewObj);
        f.views.push(viewObj);
      }
      const emulated = !!(dev && dev.emulatedPosition);
      return new XRViewerPose(token, viewerTransform, views, emulated);
    }
    getPose(space, baseSpace) {
      const f = xrFrames.get(this);
      if (!f.active) throw dom("Failed to execute 'getPose' on 'XRFrame': XRFrame is not active.", 'InvalidStateError');
      if (!(space instanceof XRSpace) || !(baseSpace instanceof XRSpace)) throw new TypeErrorC("Failed to execute 'getPose' on 'XRFrame': invalid XRSpace.");
      const s1 = spaces.get(space), s2 = spaces.get(baseSpace);
      if (!s1 || !s2 || s1.session !== f.session || s2.session !== f.session) {
        throw dom("Failed to execute 'getPose' on 'XRFrame': space does not belong to this session.", 'InvalidStateError');
      }
      const ss = sessions.get(f.session);
      if (ss.visibilityState === 'hidden') return null;
      if (s1.kind === 'reference' && s2.kind === 'reference' && s1.refType === s2.refType) {
        const rel = matMul(matInvRigid(s2.offset || matIdentity()), s1.offset || matIdentity());
        return new XRPose(token, transformFromMat(rel), false);
      }
      const m1 = resolveSpaceMatrix(f.session, space);
      const m2 = resolveSpaceMatrix(f.session, baseSpace);
      if (!m1 || !m2) return null;
      const rel = matMul(matInvRigid(m2), m1);
      const devEm = !!(ss.device && ss.device.emulatedPosition && (s1.refType === 'viewer' || s2.refType === 'viewer'));
      const ctrlEm = !!((s1.ctrl && s1.ctrl.emulatedPosition) || (s2.ctrl && s2.ctrl.emulatedPosition));
      return new XRPose(token, transformFromMat(rel), devEm || ctrlEm);
    }
    getJointPose(joint, baseSpace) {
      const f = xrFrames.get(this);
      if (!f.active) throw dom('XRFrame is not active.', 'InvalidStateError');
      const pose = this.getPose(joint, baseSpace);
      if (!pose) return null;
      const sp = spaces.get(joint);
      const j = sp && sp.ctrl && sp.ctrl.handJoints && sp.ctrl.handJoints.get(sp.jointName);
      return new XRJointPose(token, pose.transform, j ? j.radius : 0.01);
    }
    fillPoses(spacesList, baseSpace, transformsArr) {
      const f = xrFrames.get(this);
      if (!f.active) throw dom('XRFrame is not active.', 'InvalidStateError');
      if (transformsArr.length < spacesList.length * 16) throw new TypeErrorC('transforms array too small.');
      let allValid = true;
      for (let i = 0; i < spacesList.length; i++) {
        const p = this.getPose(spacesList[i], baseSpace);
        if (!p) { allValid = false; continue; }
        transformsArr.set(p.transform.matrix, i * 16);
      }
      return allValid;
    }
    fillJointRadii(jointSpaces, radii) {
      const f = xrFrames.get(this);
      if (!f.active) throw dom('XRFrame is not active.', 'InvalidStateError');
      if (radii.length < jointSpaces.length) throw new TypeErrorC('radii array too small.');
      for (let i = 0; i < jointSpaces.length; i++) {
        const sp = spaces.get(jointSpaces[i]);
        const j = sp && sp.ctrl && sp.ctrl.handJoints && sp.ctrl.handJoints.get(sp.jointName);
        radii[i] = j ? j.radius : 0.01;
      }
      return true;
    }
    getHitTestResults(hitTestSource) {
      const f = xrFrames.get(this);
      if (!f.active) throw dom('XRFrame is not active.', 'InvalidStateError');
      if (!(hitTestSource instanceof XRHitTestSource) || hitTestSource._session !== f.session || hitTestSource._canceled) {
        throw dom('Invalid XRHitTestSource.', 'InvalidStateError');
      }
      const spMat = resolveSpaceMatrix(f.session, hitTestSource._space);
      if (!spMat) return [];
      const ray = hitTestSource._offsetRay;
      const ro = transformPoint(spMat, [ray.origin.x, ray.origin.y, ray.origin.z]);
      const rd = transformDir(spMat, [ray.direction.x, ray.direction.y, ray.direction.z]);
      return computeHitTests(this, ro, rd, hitTestSource._entityTypes);
    }
    getHitTestResultsForTransientInput(hitTestSource) {
      const f = xrFrames.get(this);
      if (!f.active) throw dom('XRFrame is not active.', 'InvalidStateError');
      if (!(hitTestSource instanceof XRTransientInputHitTestSource) || hitTestSource._session !== f.session || hitTestSource._canceled) {
        throw dom('Invalid XRTransientInputHitTestSource.', 'InvalidStateError');
      }
      const ss = sessions.get(f.session);
      const out = [];
      const dev = ss.device;
      for (const src of ss.inputList) {
        if (!src.profiles.includes(hitTestSource._profile)) continue;
        if (dev && dev.inputControllers.some((c) => c.sourceBySession.get(f.session) === src && c._suppressedSelections.has(f.session))) {
          continue;
        }
        const spMat = resolveSpaceMatrix(f.session, src.targetRaySpace);
        if (!spMat) continue;
        const ray = hitTestSource._offsetRay;
        const ro = transformPoint(spMat, [ray.origin.x, ray.origin.y, ray.origin.z]);
        const rd = transformDir(spMat, [ray.direction.x, ray.direction.y, ray.direction.z]);
        const hits = computeHitTests(this, ro, rd, hitTestSource._entityTypes);
        out.push(new XRTransientInputHitTestResult(token, src, hits));
      }
      return out;
    }
    createAnchor(pose, space) {
      const f = xrFrames.get(this);
      if (!f) return PromiseC.reject(new TypeErrorC('Illegal invocation'));
      if (arguments.length < 2) return PromiseC.reject(new TypeErrorC('2 arguments required.'));
      if (!f.active) return PromiseC.reject(dom('XRFrame is not active.', 'InvalidStateError'));
      const ss = sessions.get(f.session);
      if (!ss.enabledFeatures.has('anchors')) return PromiseC.reject(dom('anchors feature not enabled.', 'NotSupportedError'));
      const spMat = resolveSpaceMatrix(f.session, space);
      if (!spMat) return PromiseC.reject(dom('Space pose unavailable.', 'InvalidStateError'));
      const anchorMat = matMul(spMat, pose.matrix);
      const dev = ss.device;
      if (dev && dev.anchorCreationCallback) {
        const anchor = new XRAnchor(token, f.session, anchorMat);
        const st = xrAnchors.get(anchor);
        const anchorController = {
          setAnchorOrigin(origin) { st.mat = matFromFakeTransform(origin); },
          pauseTracking() { st.paused = true; },
          resumeTracking() { st.paused = false; },
          stopTracking() { st.deleted = true; ss.anchors.delete(anchor); },
        };
        return PromiseC.resolve(dev.anchorCreationCallback(pose, anchorController)).then((ok) => {
          if (ok === false) throw dom('Anchor creation rejected.', 'OperationError');
          ss.anchors.add(anchor);
          return anchor;
        });
      }
      const anchor = new XRAnchor(token, f.session, anchorMat);
      ss.anchors.add(anchor);
      return PromiseC.resolve(anchor);
    }
    getLightEstimate(lightProbe) {
      const f = xrFrames.get(this);
      if (!f.active) throw dom('XRFrame is not active.', 'InvalidStateError');
      const ss = sessions.get(f.session);
      if (!ss.enabledFeatures.has('light-estimation')) throw dom('light-estimation not enabled.', 'NotSupportedError');
      const lpSt = lightProbes.get(lightProbe);
      if (!lpSt || lpSt.session !== f.session) throw dom('Invalid lightProbe.', 'InvalidStateError');
      const le = ss.device && ss.device.lightEstimate;
      if (!le) return null;
      const sh = new Float32ArrayC(le.sphericalHarmonicsCoefficients || new Float32ArrayC(27));
      const d = le.primaryLightDirection;
      const p = le.primaryLightIntensity;
      const dx = Array.isArray(d) ? d[0] : (d ? (d.x ?? 0) : 0);
      const dy = Array.isArray(d) ? d[1] : (d ? (d.y ?? 1) : 1);
      const dz = Array.isArray(d) ? d[2] : (d ? (d.z ?? 0) : 0);
      const px = Array.isArray(p) ? p[0] : (p ? (p.x ?? p.r ?? 0) : 0);
      const py = Array.isArray(p) ? p[1] : (p ? (p.y ?? p.g ?? 0) : 0);
      const pz = Array.isArray(p) ? p[2] : (p ? (p.z ?? p.b ?? 0) : 0);
      return new XRLightEstimate(token, sh, new DOMPointReadOnlyC(dx, dy, dz, 0), new DOMPointReadOnlyC(px, py, pz, 1));
    }
    getDepthInformation(view) {
      const f = xrFrames.get(this);
      const ss = sessions.get(f.session);
      if (!f.active || !f.animFrame) throw dom('XRFrame is not an active animation frame.', 'InvalidStateError');
      const vst = xrViews.get(view);
      if (!vst || vst.session !== f.session || !vst.frameActive) throw dom('Stale or invalid XRView.', 'InvalidStateError');
      if (!ss.enabledFeatures.has('depth-sensing')) throw dom('depth-sensing not enabled.', 'NotSupportedError');
      if (ss.depthUsage !== 'cpu-optimized') throw dom('Session depth usage is not cpu-optimized.', 'InvalidStateError');
      if (!ss.depthActive) return null;
      const dd = vst.depthData || (ss.device && ss.device.depthSensingData);
      if (!dd) return null;
      const rawBuf = dd.depthData instanceof ArrayBuffer ? dd.depthData.slice(0) : (ArrayBuffer.isView(dd.depthData) ? dd.depthData.buffer.slice(dd.depthData.byteOffset, dd.depthData.byteOffset + dd.depthData.byteLength) : new ArrayBuffer((dd.width || 2) * (dd.height || 2) * 2));
      let data = rawBuf;
      if (ss.matchDepthView && (dd.projectionMatrix || dd.viewOffset)) {
        const w = dd.width || 2, h = dd.height || 2;
        const bpp = ss.depthDataFormat === 'float32' ? 4 : 2;
        const out = new ArrayBuffer(rawBuf.byteLength);
        const srcU8 = new Uint8Array(rawBuf);
        const dstU8 = new Uint8Array(out);
        for (let y = 0; y < h; y++) {
          for (let x = 0; x < w; x++) {
            const sx = (x + 1) % w;
            const sy = (y + 1) % h;
            const di = (y * w + x) * bpp;
            const si = (sy * w + sx) * bpp;
            for (let b = 0; b < bpp && di + b < dstU8.length && si + b < srcU8.length; b++) {
              dstU8[di + b] = srcU8[si + b];
            }
          }
        }
        data = out;
      }
      const projMat = (!ss.matchDepthView && dd.projectionMatrix) ? new Float32ArrayC(dd.projectionMatrix) : vst.projectionMatrix;
      const viewXform = (!ss.matchDepthView && dd.viewOffset) ? transformFromMat(matMul(vst.transform.matrix, matFromFakeTransform(dd.viewOffset))) : vst.transform;
      return new XRCPUDepthInformation(token, {
        width: dd.width || 2, height: dd.height || 2,
        normDepthBufferFromNormView: dd.normDepthBufferFromNormView ? transformFromMat(matFromFakeTransform(dd.normDepthBufferFromNormView)) : new XRRigidTransform(),
        rawValueToMeters: dd.rawValueToMeters || 1.0,
        projectionMatrix: projMat,
        transform: viewXform,
        data,
        format: ss.depthDataFormat,
      });
    }
  }
  idl(XRFrame, 'XRFrame');

  // ---- XRRenderState --------------------------------------------------------------------------
  const renderStates = new WeakMapC();
  class XRRenderState {
    constructor(t, init) {
      if (t !== token) throw illegal('XRRenderState');
      renderStates.set(this, {
        depthNear: init.depthNear,
        depthFar: init.depthFar,
        inlineVerticalFieldOfView: init.inlineVerticalFieldOfView,
        baseLayer: init.baseLayer,
        layers: O.freeze((init.layers || []).slice()),
        passthroughFullyObscured: init.passthroughFullyObscured ?? null,
      });
    }
    get depthNear() { return slot(renderStates, this).depthNear; }
    get depthFar() { return slot(renderStates, this).depthFar; }
    get inlineVerticalFieldOfView() { return slot(renderStates, this).inlineVerticalFieldOfView; }
    get baseLayer() { return slot(renderStates, this).baseLayer; }
    get layers() { return slot(renderStates, this).layers; }
    get passthroughFullyObscured() { return slot(renderStates, this).passthroughFullyObscured; }
  }
  idl(XRRenderState, 'XRRenderState');

  // ---- XRSession ------------------------------------------------------------------------------
  const sessions = new WeakMapC();
  const REF_SPACE_TYPES = ['viewer', 'local', 'local-floor', 'bounded-floor', 'unbounded'];
  const sessionsActive = new SetC();

  const applyPendingRenderState = (ss) => {
    if (!ss.pendingRenderState) return;
    ss.renderState = new XRRenderState(token, ss.pendingRenderState);
    ss.pendingRenderState = null;
  };

  const scheduleSessionFrame = (sessionObj) => {
    const ss = sessions.get(sessionObj);
    if (!ss || ss.ended || ss.frameScheduled) return;
    if (!ss.rafCallbacks.size) return;
    const rs = ss.pendingRenderState || ss.renderState;
    if (!rs.baseLayer && (!rs.layers || !rs.layers.length)) return;
    if (ss.visibilityState === 'hidden') return;
    ss.frameScheduled = true;
    ss.frameTimer = setTimeout(() => {
      ss.frameScheduled = false;
      ss.frameTimer = null;
      if (ss.ended) return;
      applyPendingRenderState(ss);
      if (ss.visibilityState === 'hidden') return;
      const rsNow = ss.renderState;
      if (!rsNow.baseLayer && (!rsNow.layers || !rsNow.layers.length)) return;
      const cbs = Array.from(ss.rafCallbacks.entries());
      ss.rafCallbacks.clear();
      ss.canceledRafs = new SetC();
      if (!cbs.length) return;
      const now = performance.now();
      const frame = new XRFrame(token, sessionObj, now, true);
      const f = xrFrames.get(frame);
      f.hasViewerOrigin = true;
      f.viewerOrigin = ss.device ? ss.device.viewerOrigin : null;
      f.active = true;
      ss.inAnimFrame = true;
      try {
        for (const [id, cb] of cbs) {
          if (ss.ended) break;
          if (ss.canceledRafs.has(id)) continue;
          try { cb(now, frame); } catch (e) { setTimeout(() => { throw e; }, 0); }
        }
      } finally {
        ss.canceledRafs = null;
        if (!ss.ended && ss.pendingRenderState) applyPendingRenderState(ss);
        PromiseC.resolve().then(() => {
          f.active = false;
          ss.inAnimFrame = false;
          for (const v of f.views) {
            const vst = xrViews.get(v);
            if (vst) vst.frameActive = false;
          }
        });
      }
      if (ss.rafCallbacks.size && !ss.ended) scheduleSessionFrame(sessionObj);
    }, 16);
  };

  class XRSession extends EventTargetC {
    constructor(t, info) {
      if (t !== token) throw illegal('XRSession');
      super();
      ownTag(this, new.target);
      sessions.set(this, info);
      sessionsActive.add(this);
    }
    get visibilityState() { return slot(sessions, this).visibilityState; }
    get frameRate() { return slot(sessions, this).frameRate; }
    get supportedFrameRates() { return slot(sessions, this).supportedFrameRates; }
    get renderState() { return slot(sessions, this).renderState; }
    get inputSources() { return slot(sessions, this).inputSources; }
    get trackedSources() { return slot(sessions, this).trackedSources; }
    get environmentBlendMode() { return slot(sessions, this).environmentBlendMode; }
    get interactionMode() { return slot(sessions, this).interactionMode; }
    get domOverlayState() { return slot(sessions, this).domOverlayState; }
    get enabledFeatures() { return O.freeze(Array.from(slot(sessions, this).enabledFeatures)); }
    get persistentAnchors() { return O.freeze(Array.from(slot(sessions, this).persistentAnchors.keys())); }
    get maxRenderLayers() { return slot(sessions, this).enabledFeatures.has('layers') ? 16 : 1; }
    get isSystemKeyboardSupported() { slot(sessions, this); return false; }
    get preferredReflectionFormat() {
      const ss = sessions.get(this);
      if (!ss.enabledFeatures.has('light-estimation')) throw dom('light-estimation not enabled.', 'InvalidStateError');
      return 'srgba8';
    }
    get depthUsage() {
      const ss = sessions.get(this);
      if (!ss.enabledFeatures.has('depth-sensing')) throw dom('depth-sensing not enabled.', 'InvalidStateError');
      return ss.depthUsage;
    }
    get depthDataFormat() {
      const ss = sessions.get(this);
      if (!ss.enabledFeatures.has('depth-sensing')) throw dom('depth-sensing not enabled.', 'InvalidStateError');
      return ss.depthDataFormat;
    }
    get depthType() {
      const ss = sessions.get(this);
      if (!ss.enabledFeatures.has('depth-sensing')) throw dom('depth-sensing not enabled.', 'InvalidStateError');
      return ss.depthType;
    }
    get depthActive() {
      const ss = sessions.get(this);
      if (!ss.enabledFeatures.has('depth-sensing')) throw dom('depth-sensing not enabled.', 'InvalidStateError');
      return ss.depthActive;
    }
    pauseDepthSensing() {
      const ss = sessions.get(this);
      if (ss.ended) throw dom('Session has ended.', 'InvalidStateError');
      if (!ss.enabledFeatures.has('depth-sensing')) throw dom('depth-sensing not enabled.', 'InvalidStateError');
      if (!ss.inAnimFrame) throw dom('pauseDepthSensing may only be called inside an animation frame.', 'InvalidStateError');
      ss.depthActive = false;
    }
    resumeDepthSensing() {
      const ss = sessions.get(this);
      if (ss.ended) throw dom('Session has ended.', 'InvalidStateError');
      if (!ss.enabledFeatures.has('depth-sensing')) throw dom('depth-sensing not enabled.', 'InvalidStateError');
      if (!ss.inAnimFrame) throw dom('resumeDepthSensing may only be called inside an animation frame.', 'InvalidStateError');
      ss.depthActive = true;
    }
    initiateRoomCapture() {
      const ss = sessions.get(this);
      if (!ss) return PromiseC.reject(new TypeErrorC('Illegal invocation'));
      if (ss.ended) return PromiseC.reject(dom('Session has ended.', 'InvalidStateError'));
      if (!ss.enabledFeatures.has('plane-detection')) return PromiseC.reject(dom('plane-detection not enabled.', 'NotSupportedError'));
      if (ss.roomCaptureCalled) return PromiseC.reject(dom('initiateRoomCapture already called.', 'InvalidStateError'));
      ss.roomCaptureCalled = true;
      return PromiseC.resolve();
    }
    updateRenderState(state = {}) {
      const ss = sessions.get(this);
      if (ss.ended) throw dom("Failed to execute 'updateRenderState' on 'XRSession': session has ended.", 'InvalidStateError');
      const d = (state && typeof state === 'object') ? state : {};
      if (d.baseLayer !== undefined && d.baseLayer !== null) {
        const l = webglLayers.get(d.baseLayer);
        if (!l || l.session !== this) throw dom("Failed to execute 'updateRenderState' on 'XRSession': baseLayer does not belong to this session.", 'InvalidStateError');
      }
      if (d.inlineVerticalFieldOfView !== undefined && d.inlineVerticalFieldOfView !== null) {
        if (ss.mode !== 'inline') throw dom("Failed to execute 'updateRenderState' on 'XRSession': inlineVerticalFieldOfView is only valid for inline sessions.", 'InvalidStateError');
      }
      if (d.baseLayer !== undefined && d.layers !== undefined) {
        throw dom('Cannot specify both baseLayer and layers.', 'NotSupportedError');
      }
      const base = ss.pendingRenderState || {
        depthNear: ss.renderState.depthNear,
        depthFar: ss.renderState.depthFar,
        inlineVerticalFieldOfView: ss.renderState.inlineVerticalFieldOfView,
        baseLayer: ss.renderState.baseLayer,
        layers: Array.from(ss.renderState.layers),
      };
      if (d.depthNear !== undefined) base.depthNear = MathC.max(0.0, +d.depthNear);
      if (d.depthFar !== undefined) base.depthFar = MathC.max(0.0, +d.depthFar);
      if (d.inlineVerticalFieldOfView !== undefined) base.inlineVerticalFieldOfView = MathC.max(0.01, MathC.min(MathC.PI - 0.01, +d.inlineVerticalFieldOfView));
      if (d.baseLayer !== undefined) { base.baseLayer = d.baseLayer; base.layers = []; }
      if (d.layers !== undefined) {
        const list = Array.from(d.layers);
        if (new SetC(list).size !== list.length) {
          throw new TypeErrorC('Duplicate layers in renderState.');
        }
        for (const l of list) {
          const wl = webglLayers.get(l);
          if (wl && wl.session !== this) {
            throw new TypeErrorC('Layer does not belong to this session.');
          }
        }
        if (!ss.enabledFeatures.has('layers') && list.some((l) => !(l instanceof XRProjectionLayer))) {
          throw dom('Non-projection layers require the layers feature.', 'NotSupportedError');
        }
        if (list.length > this.maxRenderLayers) throw dom('Too many layers in renderState.', 'NotSupportedError');
        base.layers = list;
        base.baseLayer = null;
      }
      ss.pendingRenderState = base;
      if (!ss.inAnimFrame) {
        // Apply on next tick / animation frame
        task(() => {
          if (!ss.ended && ss.pendingRenderState) applyPendingRenderState(ss);
        });
      }
      scheduleSessionFrame(this);
    }
    updateTargetFrameRate(rate) {
      const ss = sessions.get(this);
      if (!ss) return PromiseC.reject(new TypeErrorC('Illegal invocation'));
      if (arguments.length < 1) return PromiseC.reject(new TypeErrorC('1 argument required.'));
      if (ss.ended) return PromiseC.reject(dom('Session has ended.', 'InvalidStateError'));
      ss.frameRate = +rate;
      return PromiseC.resolve();
    }
    requestReferenceSpace(type) {
      const ss = sessions.get(this);
      if (!ss) return PromiseC.reject(new TypeErrorC('Illegal invocation'));
      if (arguments.length < 1) return PromiseC.reject(new TypeErrorC('1 argument required.'));
      if (ss.ended) return PromiseC.reject(dom("Failed to execute 'requestReferenceSpace' on 'XRSession': session has ended.", 'InvalidStateError'));
      const t = String(type);
      if (!REF_SPACE_TYPES.includes(t)) return PromiseC.reject(new TypeErrorC(`Invalid XRReferenceSpaceType '${t}'.`));
      if (!ss.enabledFeatures.has(t)) {
        return PromiseC.reject(dom(`Reference space '${t}' is not enabled for this session.`, 'NotSupportedError'));
      }
      const info = { kind: 'reference', refType: t, session: this, offset: matIdentity(), handlers: null };
      const sp = t === 'bounded-floor' ? new XRBoundedReferenceSpace(token, info) : new XRReferenceSpace(token, info);
      ss.refSpaces.add(sp);
      return PromiseC.resolve(sp);
    }
    requestAnimationFrame(callback) {
      const ss = slot(sessions, this);
      if (ss.ended) return 0;
      if (typeof callback !== 'function') throw new TypeErrorC("Failed to execute 'requestAnimationFrame' on 'XRSession': parameter 1 is not a function.");
      const handle = ++ss.nextRafId;
      ss.rafCallbacks.set(handle, callback);
      scheduleSessionFrame(this);
      return handle;
    }
    cancelAnimationFrame(handle) {
      const ss = slot(sessions, this);
      if (arguments.length < 1) throw new TypeErrorC("Failed to execute 'cancelAnimationFrame' on 'XRSession': 1 argument required.");
      ss.rafCallbacks.delete(handle);
      if (ss.canceledRafs) ss.canceledRafs.add(handle);
    }
    restorePersistentAnchor(uuid) {
      const ss = sessions.get(this);
      if (!ss) return PromiseC.reject(new TypeErrorC('Illegal invocation'));
      if (arguments.length < 1) return PromiseC.reject(new TypeErrorC('1 argument required.'));
      if (ss.ended) return PromiseC.reject(dom('Session has ended.', 'InvalidStateError'));
      if (!ss.enabledFeatures.has('anchors')) return PromiseC.reject(dom('anchors feature not enabled.', 'NotSupportedError'));
      const key = String(uuid);
      const mat = ss.persistentAnchors.get(key);
      if (!mat) return PromiseC.reject(dom('Persistent anchor not found.', 'InvalidStateError'));
      const anchor = new XRAnchor(token, this, mat);
      xrAnchors.get(anchor).handle = key;
      ss.anchors.add(anchor);
      return PromiseC.resolve(anchor);
    }
    deletePersistentAnchor(uuid) {
      const ss = sessions.get(this);
      if (!ss) return PromiseC.reject(new TypeErrorC('Illegal invocation'));
      if (arguments.length < 1) return PromiseC.reject(new TypeErrorC('1 argument required.'));
      if (ss.ended) return PromiseC.reject(dom('Session has ended.', 'InvalidStateError'));
      if (!ss.enabledFeatures.has('anchors')) return PromiseC.reject(dom('anchors feature not enabled.', 'NotSupportedError'));
      const key = String(uuid);
      if (!ss.persistentAnchors.delete(key)) return PromiseC.reject(dom('Persistent anchor not found.', 'InvalidStateError'));
      return PromiseC.resolve();
    }
    requestHitTestSource(options) {
      const ss = sessions.get(this);
      if (!ss) return PromiseC.reject(new TypeErrorC('Illegal invocation'));
      if (ss.ended) return PromiseC.reject(dom('Session has ended.', 'InvalidStateError'));
      if (!ss.enabledFeatures.has('hit-test')) return PromiseC.reject(dom('hit-test not enabled.', 'NotSupportedError'));
      if (!options || !(options.space instanceof XRSpace)) return PromiseC.reject(new TypeErrorC('space is required.'));
      if (options.offsetRay !== undefined && !(options.offsetRay instanceof XRRay)) return PromiseC.reject(new TypeErrorC('offsetRay must be an XRRay.'));
      const sp = spaces.get(options.space);
      if (!sp || sp.session !== this) return PromiseC.reject(dom('space does not belong to this session.', 'InvalidStateError'));
      const ray = options.offsetRay !== undefined ? options.offsetRay : new XRRay();
      const src = new XRHitTestSource(token, this, options.space, ray, options.entityTypes || null);
      ss.hitTestSources.add(src);
      return PromiseC.resolve(src);
    }
    requestHitTestSourceForTransientInput(options) {
      const ss = sessions.get(this);
      if (!ss) return PromiseC.reject(new TypeErrorC('Illegal invocation'));
      if (ss.ended) return PromiseC.reject(dom('Session has ended.', 'InvalidStateError'));
      if (!ss.enabledFeatures.has('hit-test')) return PromiseC.reject(dom('hit-test not enabled.', 'NotSupportedError'));
      if (!options || !options.profile) return PromiseC.reject(new TypeErrorC('profile is required.'));
      if (options.offsetRay !== undefined && !(options.offsetRay instanceof XRRay)) return PromiseC.reject(new TypeErrorC('offsetRay must be an XRRay.'));
      const ray = options.offsetRay !== undefined ? options.offsetRay : new XRRay();
      const src = new XRTransientInputHitTestSource(token, this, String(options.profile), ray, options.entityTypes || null);
      ss.transientHitTestSources.add(src);
      return PromiseC.resolve(src);
    }
    requestLightProbe(options = {}) {
      const ss = sessions.get(this);
      if (!ss) return PromiseC.reject(new TypeErrorC('Illegal invocation'));
      if (ss.ended) return PromiseC.reject(dom('Session has ended.', 'InvalidStateError'));
      if (!ss.enabledFeatures.has('light-estimation')) return PromiseC.reject(dom('light-estimation not enabled.', 'NotSupportedError'));
      const fmt = (options && options.reflectionFormat) || 'srgba8';
      const probe = new XRLightProbe(token, this, fmt);
      ss.lightProbes.add(probe);
      return PromiseC.resolve(probe);
    }
    end() {
      const ss = sessions.get(this);
      if (!ss) return PromiseC.reject(new TypeErrorC('Illegal invocation'));
      if (ss.ended) return PromiseC.resolve();
      ss.ended = true;
      if (ss.domOverlayState && native.setDomOverlay) native.setDomOverlay(null);
      if (ss.frameTimer) { clearTimeout(ss.frameTimer); ss.frameTimer = null; }
      ss.frameScheduled = false;
      ss.rafCallbacks.clear();
      for (const src of ss.inputList) {
        const ist = inputSourcesMap.get(src);
        if (ist && ist.gamepad) ist.gamepad.connected = false;
      }
      sessionsActive.delete(this);
      if (xrSystemState.activeImmersive === this) xrSystemState.activeImmersive = null;
      return new PromiseC((resolve) => {
        task(() => {
          const prev = simulatedActivation;
          simulatedActivation = true;
          try {
            fire(this, new XRSessionEvent('end', { session: this }));
          } finally {
            simulatedActivation = prev;
          }
          resolve();
        });
      });
    }
  }
  for (const ev of ['end', 'inputsourceschange', 'select', 'selectstart', 'selectend', 'squeeze', 'squeezestart', 'squeezeend', 'visibilitychange', 'frameratechange']) {
    handler(XRSession, ev, (o) => sessions.get(o));
  }
  idl(XRSession, 'XRSession');

  // ---- FakeXRInputController & FakeXRDevice (WebXR Test API) ----------------------------------
  const computeGamepadAxes = (ctrl) => {
    const tp = ctrl.buttons.find((b) => b.buttonType === 'touchpad');
    const ts = ctrl.buttons.find((b) => b.buttonType === 'thumbstick');
    if (tp && ts) return [tp.xValue || 0, tp.yValue || 0, ts.xValue || 0, ts.yValue || 0];
    if (tp) return [tp.xValue || 0, tp.yValue || 0];
    if (ts) return [ts.xValue || 0, ts.yValue || 0];
    return ctrl.axes.slice();
  };
  const makeFakeGamepad = (ctrl) => {
    if (!ctrl.supportedButtons || !ctrl.supportedButtons.length) return null;
    const primary = { pressed: !!ctrl.selecting, touched: !!ctrl.selecting, value: ctrl.selecting ? 1 : 0 };
    return {
      id: '', index: -1, connected: ctrl.connected, timestamp: performance.now(),
      mapping: 'xr-standard',
      axes: computeGamepadAxes(ctrl),
      buttons: [primary, ...ctrl.buttons.map((b) => ({ pressed: !!b.pressed, touched: !!b.touched, value: +b.pressedValue || (b.pressed ? 1 : 0) }))],
    };
  };
  const updateFakeGamepadInPlace = (gp, ctrl) => {
    gp.connected = ctrl.connected;
    gp.timestamp = performance.now();
    if (gp.buttons.length > 0) {
      gp.buttons[0].pressed = !!ctrl.selecting;
      gp.buttons[0].touched = !!ctrl.selecting;
      gp.buttons[0].value = ctrl.selecting ? 1 : 0;
    }
    for (let i = 0; i < ctrl.buttons.length; i++) {
      const b = ctrl.buttons[i];
      const gb = gp.buttons[i + 1];
      if (gb) {
        gb.pressed = !!b.pressed;
        gb.touched = !!b.touched;
        gb.value = +b.pressedValue || (b.pressed ? 1 : 0);
      }
    }
    const ax = computeGamepadAxes(ctrl);
    for (let i = 0; i < ax.length; i++) gp.axes[i] = ax[i];
    gp.axes.length = ax.length;
  };

  class FakeXRInputController {
    constructor(device, init) {
      this.device = device;
      this.handedness = init.handedness || 'none';
      this.targetRayMode = init.targetRayMode || 'tracked-pointer';
      this.pointerOrigin = init.pointerOrigin ? matFromFakeTransform(init.pointerOrigin) : null;
      this.gripOrigin = init.gripOrigin ? matFromFakeTransform(init.gripOrigin) : null;
      this.emulatedPosition = !!init.emulatedPosition;
      this.profiles = O.freeze(Array.isArray(init.profiles) ? init.profiles.slice() : []);
      this.supportedButtons = Array.isArray(init.supportedButtons) ? init.supportedButtons.slice() : [];
      this.buttons = this.supportedButtons.map((b) => ({
        buttonType: b.buttonType,
        pressed: !!b.pressed,
        touched: !!b.touched,
        pressedValue: b.value !== undefined ? +b.value : (b.pressedValue || 0),
        xValue: +b.xValue || 0,
        yValue: +b.yValue || 0,
      }));
      this.axes = [];
      this.handJoints = null;
      this.connected = true;
      this.selecting = false;
      this.squeezing = false;
      this.overlayPointerPosition = null;
      this._suppressedSelections = new SetC();
      this.sourceBySession = new MapC();
      if (init.selectionStarted) this.selecting = true;
      this._attachToActiveSessions();
      if (init.selectionClicked) {
        this._fireClickSequence();
      }
    }
    _makeSourceForSession(sessionObj) {
      const targetRaySpace = new XRSpace(token, { kind: 'input-ray', session: sessionObj, ctrl: this });
      const gripSpace = (this.gripOrigin || this.targetRayMode === 'tracked-pointer')
        ? new XRSpace(token, { kind: 'input-grip', session: sessionObj, ctrl: this })
        : null;
      let hand = null;
      const ss = sessions.get(sessionObj);
      if (this.handJoints && ss && ss.enabledFeatures.has('hand-tracking')) {
        const m = new MapC();
        for (const jn of JOINT_NAMES) m.set(jn, new XRJointSpace(token, { kind: 'joint', jointName: jn, session: sessionObj, ctrl: this }));
        hand = new XRHand(token, m);
      }
      const src = new XRInputSource(token, {
        handedness: this.handedness, targetRayMode: this.targetRayMode,
        targetRaySpace, gripSpace, profiles: this.profiles,
        gamepad: makeFakeGamepad(this), hand,
      });
      this.sourceBySession.set(sessionObj, src);
      return src;
    }
    _attachToActiveSessions() {
      for (const s of sessionsActive) {
        const ss = sessions.get(s);
        if (!ss || ss.ended || ss.device !== this.device) continue;
        if (this.sourceBySession.has(s)) continue;
        const src = this._makeSourceForSession(s);
        ss.inputList.push(src);
        task(() => {
          if (!ss.ended) fire(s, new XRInputSourcesChangeEvent('inputsourceschange', { session: s, added: [src], removed: [] }));
        });
      }
    }
    _syncSources() {
      for (const [s, src] of this.sourceBySession) {
        const st = inputSourcesMap.get(src);
        if (!st) continue;
        st.handedness = this.handedness;
        st.targetRayMode = this.targetRayMode;
        st.profiles = this.profiles.slice();
        st.gripSpace = this.gripOrigin ? (st.gripSpace || new XRSpace(token, { kind: 'input-grip', session: s, ctrl: this })) : null;
        if (this.supportedButtons.length > 0 && st.gamepad) {
          updateFakeGamepadInPlace(st.gamepad, this);
        } else {
          st.gamepad = makeFakeGamepad(this);
        }
      }
    }
    _fireInputEvent(name, onlySessions = null) {
      for (const [s, src] of this.sourceBySession) {
        if (onlySessions && onlySessions.has(s)) continue;
        const ss = sessions.get(s);
        if (!ss || ss.ended) continue;
        task(() => {
          if (ss.ended) return;
          const frame = new XRFrame(token, s, performance.now(), false);
          const f = xrFrames.get(frame);
          f.active = true;
          try {
            fire(s, new XRInputSourceEvent(name, { frame, inputSource: src }));
          } finally {
            f.active = false;
          }
        });
      }
    }
    _fireClickSequence() {
      for (const [s, src] of this.sourceBySession) {
        const ss = sessions.get(s);
        if (!ss || ss.ended) continue;
        task(() => {
          if (ss.ended) return;
          const dispatch = (name) => {
            const frame = new XRFrame(token, s, performance.now(), false);
            const f = xrFrames.get(frame);
            f.active = true;
            try {
              fire(s, new XRInputSourceEvent(name, { frame, inputSource: src }));
            } finally {
              f.active = false;
            }
          };
          dispatch('selectstart');
          if (!ss.ended) dispatch('select');
          dispatch('selectend');
        });
      }
    }
    _recreateSources() {
      for (const [s, oldSrc] of Array.from(this.sourceBySession.entries())) {
        const oldSt = inputSourcesMap.get(oldSrc);
        if (oldSt && oldSt.gamepad) oldSt.gamepad.connected = false;
        const ss = sessions.get(s);
        if (!ss || ss.ended) continue;
        const newSrc = this._makeSourceForSession(s);
        const idx = ss.inputList.indexOf(oldSrc);
        if (idx >= 0) ss.inputList[idx] = newSrc;
        else ss.inputList.push(newSrc);
        task(() => {
          if (!ss.ended) fire(s, new XRInputSourcesChangeEvent('inputsourceschange', { session: s, added: [newSrc], removed: [oldSrc] }));
        });
      }
    }
    setHandedness(h) {
      if (this.handedness === h) return;
      this.handedness = h;
      this._recreateSources();
    }
    setTargetRayMode(m) {
      if (this.targetRayMode === m) return;
      this.targetRayMode = m;
      this._recreateSources();
    }
    setProfiles(p) {
      const next = Array.from(p);
      const same = next.length === this.profiles.length && next.every((v, i) => v === this.profiles[i]);
      if (same) return;
      this.profiles = O.freeze(next);
      this._recreateSources();
    }
    setGripOrigin(t, emulated = false) { this.gripOrigin = matFromFakeTransform(t); this.emulatedPosition = !!emulated; this._syncSources(); }
    clearGripOrigin() { this.gripOrigin = null; this._syncSources(); }
    setPointerOrigin(t, emulated = false) { this.pointerOrigin = t ? matFromFakeTransform(t) : null; this.emulatedPosition = !!emulated; }
    clearPointerOrigin() { this.pointerOrigin = null; }
    disconnect() {
      if (!this.connected) return;
      this.connected = false;
      for (const [s, src] of Array.from(this.sourceBySession.entries())) {
        const ist = inputSourcesMap.get(src);
        if (ist && ist.gamepad) ist.gamepad.connected = false;
        const ss = sessions.get(s);
        if (!ss || ss.ended) continue;
        const idx = ss.inputList.indexOf(src);
        if (idx >= 0) ss.inputList.splice(idx, 1);
        this.sourceBySession.delete(s);
        task(() => {
          if (!ss.ended) fire(s, new XRInputSourcesChangeEvent('inputsourceschange', { session: s, added: [], removed: [src] }));
        });
      }
    }
    reconnect() {
      if (this.connected) return;
      this.connected = true;
      this._attachToActiveSessions();
    }
    setOverlayPointerPosition(x, y) {
      this.overlayPointerPosition = { x: +x, y: +y };
      this._suppressedSelections.clear();
    }
    clearOverlayPointerPosition() {
      this.overlayPointerPosition = null;
      this._suppressedSelections.clear();
    }
    startSelection() {
      if (this.selecting) return;
      this.selecting = true;
      this._suppressedSelections.clear();
      for (const [s, src] of this.sourceBySession) {
        const ss = sessions.get(s);
        if (!ss || ss.ended || !ss.domOverlayRoot || !this.overlayPointerPosition) continue;
        if (typeof document === 'undefined' || !document.elementFromPoint) continue;
        const hitEl = document.elementFromPoint(this.overlayPointerPosition.x, this.overlayPointerPosition.y);
        if (!hitEl || (hitEl !== ss.domOverlayRoot && !ss.domOverlayRoot.contains(hitEl))) continue;
        const tag = hitEl.tagName;
        const rawUrl = hitEl.getAttribute ? (hitEl.getAttribute('src') || hitEl.getAttribute('data') || '') : '';
        const isCrossOrigin = (tag === 'IFRAME' || tag === 'OBJECT') && (!hitEl.contentDocument || /^(?:data:|blob:)/i.test(String(rawUrl)));
        if (isCrossOrigin) {
          this._suppressedSelections.add(s);
          continue;
        }
        const frame = new XRFrame(token, s, performance.now(), false);
        const f = xrFrames.get(frame);
        f.active = true;
        let notCanceled = true;
        try {
          notCanceled = hitEl.dispatchEvent(new XRInputSourceEvent('beforexrselect', {
            bubbles: true, cancelable: true, frame, inputSource: src,
          }));
        } finally {
          f.active = false;
        }
        if (!notCanceled) this._suppressedSelections.add(s);
      }
      this._fireInputEvent('selectstart', this._suppressedSelections);
    }
    endSelection() {
      if (!this.selecting) return;
      this.selecting = false;
      this._fireInputEvent('select', this._suppressedSelections);
      this._fireInputEvent('selectend', this._suppressedSelections);
    }
    simulateSelect() {
      this.startSelection();
      this.endSelection();
    }
    setSupportedButtons(btns) {
      const hadGamepad = this.supportedButtons.length > 0;
      this.supportedButtons = Array.from(btns || []);
      this.buttons = this.supportedButtons.map((b) => ({
        buttonType: b.buttonType,
        pressed: !!b.pressed,
        touched: !!b.touched,
        pressedValue: b.value !== undefined ? +b.value : (b.pressedValue || 0),
        xValue: +b.xValue || 0,
        yValue: +b.yValue || 0,
      }));
      const hasGamepad = this.supportedButtons.length > 0;
      if (hadGamepad !== hasGamepad) {
        for (const [s, oldSrc] of Array.from(this.sourceBySession.entries())) {
          const oldSt = inputSourcesMap.get(oldSrc);
          if (oldSt && oldSt.gamepad) oldSt.gamepad.connected = false;
          const ss = sessions.get(s);
          if (!ss || ss.ended) continue;
          const newSrc = this._makeSourceForSession(s);
          const idx = ss.inputList.indexOf(oldSrc);
          if (idx >= 0) ss.inputList[idx] = newSrc;
          else ss.inputList.push(newSrc);
          task(() => {
            if (!ss.ended) fire(s, new XRInputSourcesChangeEvent('inputsourceschange', { session: s, added: [newSrc], removed: [oldSrc] }));
          });
        }
      } else {
        this._syncSources();
      }
    }
    updateButtonState(btn) {
      const b = this.buttons.find((x) => x.buttonType === btn.buttonType);
      if (b) {
        const wasPressed = b.pressed;
        b.pressed = !!btn.pressed;
        b.touched = !!btn.touched;
        b.pressedValue = btn.value !== undefined ? +btn.value : (btn.pressedValue !== undefined ? +btn.pressedValue : (b.pressed ? 1 : 0));
        if (btn.xValue !== undefined) b.xValue = +btn.xValue;
        if (btn.yValue !== undefined) b.yValue = +btn.yValue;
        if (btn.buttonType === 'grip') {
          if (!wasPressed && b.pressed) { this.squeezing = true; this._fireInputEvent('squeezestart'); }
          else if (wasPressed && !b.pressed) { this.squeezing = false; this._fireInputEvent('squeeze'); this._fireInputEvent('squeezeend'); }
        }
      }
      this._syncSources();
    }
    updateAxes(axes) { this.axes = Array.from(axes || []); this._syncSources(); }
    updateHandJoints(joints) {
      if (!joints) { this.handJoints = null; return; }
      const m = new MapC();
      for (const j of joints) {
        m.set(j.jointName, { mat: matFromFakeTransform(j.transform), radius: j.radius || 0.01 });
      }
      this.handJoints = m;
    }
  }

  class FakeXRDevice {
    constructor(init = {}) {
      this.connected = true;
      this.supportsImmersive = !!init.supportsImmersive;
      this.supportedModes = Array.isArray(init.supportedModes)
        ? init.supportedModes.slice()
        : (init.supportsImmersive ? ['inline', 'immersive-vr'] : ['inline']);
      this.supportedFeatures = new SetC(Array.isArray(init.supportedFeatures) ? init.supportedFeatures : ['viewer', 'local']);
      this.views = Array.isArray(init.views) ? init.views.slice() : [];
      this.secondaryViews = Array.isArray(init.secondaryViews) ? init.secondaryViews.slice() : [];
      this.viewerOrigin = init.viewerOrigin ? matFromFakeTransform(init.viewerOrigin) : null;
      this.defaultFramebufferScale_ = 0.5;
      this.emulatedPosition = false;
      this.floorOrigin = init.floorOrigin ? matFromFakeTransform(init.floorOrigin) : null;
      this.boundsGeometry = Array.isArray(init.boundsCoordinates)
        ? init.boundsCoordinates.slice()
        : (Array.isArray(init.boundsGeometry) ? init.boundsGeometry.slice() : null);
      this.environmentBlendMode = init.environmentBlendMode || null;
      this.interactionMode = init.interactionMode || 'world-space';
      this.depthSensingConfiguration = init.depthSensingConfiguration || null;
      this.depthSensingData = init.depthSensingData || null;
      this.depthSupport = init.depthSupport || null;
      this.world = init.world || null;
      this.incompletePlaneData = false;
      this.lightEstimate = null;
      this.anchorCreationCallback = null;
      this.inputControllers = [];
      this.planes = [];
    }
    disconnect() {
      this.connected = false;
      if (xrSystemState.device === this) xrSystemState.device = null;
      const ends = [];
      for (const s of Array.from(sessionsActive)) {
        const ss = sessions.get(s);
        if (ss && ss.device === this) ends.push(s.end());
      }
      return PromiseC.all(ends).then(() => undefined);
    }
    setViewerOrigin(origin, emulatedPosition = false) {
      if (!origin || typeof origin !== 'object') throw new TypeErrorC('origin is required.');
      this.viewerOrigin = matFromFakeTransform(origin);
      this.emulatedPosition = !!emulatedPosition;
    }
    clearViewerOrigin() { this.viewerOrigin = null; }
    setViews(views, secondaryViews = []) {
      this.views = Array.from(views || []);
      this.secondaryViews = Array.from(secondaryViews || []);
      for (const s of sessionsActive) {
        const ss = sessions.get(s);
        if (!ss || ss.ended || ss.device !== this) continue;
        for (let idx = 0; idx < this.views.length; idx++) {
          const v = this.views[idx];
          if (v && v.visibilityMask) {
            const vm = v.visibilityMask;
            const eye = v.eye || 'none';
            const verts = new Float32ArrayC(vm.vertices || []);
            const inds = new Uint32Array(vm.indices || []);
            const viewIndex = idx;
            task(() => {
              if (ss.ended) return;
              const ev = new EventC('visibilitymaskchange');
              O.defineProperties(ev, {
                session: { value: s, enumerable: true },
                eye: { value: eye, enumerable: true },
                index: { value: viewIndex, enumerable: true },
                vertices: { value: verts, enumerable: true },
                indices: { value: inds, enumerable: true },
              });
              fire(s, ev);
            });
          }
        }
      }
    }
    setFloorOrigin(origin) { this.floorOrigin = matFromFakeTransform(origin); }
    clearFloorOrigin() { this.floorOrigin = null; }
    setBoundsGeometry(bounds) { this.boundsGeometry = Array.from(bounds || []); }
    simulateVisibilityChange(state) {
      for (const s of sessionsActive) {
        const ss = sessions.get(s);
        if (!ss || ss.ended || ss.device !== this) continue;
        if (ss.visibilityState !== state) {
          ss.visibilityState = state;
          task(() => {
            if (!ss.ended) {
              fire(s, new XRSessionEvent('visibilitychange', { session: s }));
              if (state !== 'hidden') scheduleSessionFrame(s);
            }
          });
        }
      }
    }
    simulateResetPose() {
      for (const s of sessionsActive) {
        const ss = sessions.get(s);
        if (!ss || ss.ended || ss.device !== this) continue;
        for (const sp of ss.refSpaces) {
          task(() => {
            if (!ss.ended) fire(sp, new XRReferenceSpaceEvent('reset', { referenceSpace: sp }));
          });
        }
      }
    }
    simulateInputSourceConnection(init) {
      const ctrl = new FakeXRInputController(this, init || {});
      this.inputControllers.push(ctrl);
      return ctrl;
    }
    setWorld(world) {
      this.world = world;
      this.incompletePlaneData = false;
      // Also populate planes from world hitTestRegions if plane-detection is active
      if (world && Array.isArray(world.hitTestRegions)) {
        this._syncPlanesFromWorld(world);
      } else {
        this._syncPlanesFromWorld(null);
      }
    }
    clearWorld() {
      this.world = null;
      this._syncPlanesFromWorld(null);
    }
    _syncPlanesFromWorld(world) {
      for (const s of sessionsActive) {
        const ss = sessions.get(s);
        if (!ss || ss.ended || ss.device !== this || !ss.enabledFeatures.has('plane-detection')) continue;
        ss.planes.clear();
        if (!world || this.incompletePlaneData) continue;
        for (const reg of world.hitTestRegions || []) {
          if (reg.type !== 'plane') continue;
          const pi = reg.planeInfo || {};
          const pts = [];
          if (Array.isArray(pi.polygon) && pi.polygon.length) {
            for (const v of pi.polygon) pts.push(new DOMPointReadOnlyC(v.x || 0, v.y || 0, v.z || 0, 1));
          } else {
            for (const f of reg.faces || []) for (const v of f.vertices || []) pts.push(new DOMPointReadOnlyC(v.x || 0, v.y || 0, v.z || 0, 1));
          }
          const plane = new XRPlane(token, s, {
            polygon: O.freeze(pts),
            orientation: pi.orientation || 'horizontal',
            lastChangedTime: performance.now(),
            mat: pi.origin ? matFromFakeTransform(pi.origin) : matIdentity(),
            semanticLabel: pi.semanticLabel,
          });
          ss.planes.add(plane);
        }
      }
    }
    setAnchorCreationCallback(cb) { this.anchorCreationCallback = cb; }
    setLightEstimate(init) { this.lightEstimate = init || null; }
    setDepthSensingData(data) { this.depthSensingData = data || null; }
    clearDepthSensingData() { this.depthSensingData = null; }
    simulateIncompletePlaneDetectionData() {
      this.incompletePlaneData = true;
      for (const s of sessionsActive) {
        const ss = sessions.get(s);
        if (ss && ss.device === this) ss.planes.clear();
      }
    }
  }

  // ---- XRSystem & WebXR Test API (`navigator.xr` & `navigator.xr.test`) -----------------------
  const xrSystemState = {
    device: null,
    activeImmersive: null,
    handlers: O.create(null),
  };

  let simulatedActivation = false;
  const xrTestApi = {
    simulateDeviceConnection(init) {
      const dev = new FakeXRDevice(init || {});
      xrSystemState.device = dev;
      if (native.xrSpatialTrackingAllowed()) {
        task(() => fire(xrSingleton, new EventC('devicechange')));
      }
      return PromiseC.resolve(dev);
    },
    disconnectAllDevices() {
      const d = xrSystemState.device;
      xrSystemState.device = null;
      const p = d ? d.disconnect() : PromiseC.resolve();
      const ends = [];
      for (const s of Array.from(sessionsActive)) ends.push(s.end());
      return PromiseC.all([p, ...ends]).then(() => undefined);
    },
    simulateUserActivation(fn) {
      native.notifyActivation();
      const prev = simulatedActivation;
      simulatedActivation = true;
      try {
        if (typeof fn === 'function') fn();
      } finally {
        simulatedActivation = prev;
      }
    },
  };

  const SESSION_MODES = ['inline', 'immersive-vr', 'immersive-ar'];

  class XRSystem extends EventTargetC {
    constructor(t) {
      if (t !== token) throw illegal('XRSystem');
      super();
      ownTag(this, new.target);
    }
    get test() { return xrTestApi; }
    isSessionSupported(mode) {
      const m = String(mode);
      if (!SESSION_MODES.includes(m)) return PromiseC.reject(new TypeErrorC(`Invalid XRSessionMode '${m}'.`));
      if (m === 'inline') return PromiseC.resolve(true);
      if (!native.xrSpatialTrackingAllowed()) {
        return PromiseC.reject(dom("XR spatial tracking is not allowed in this document.", 'SecurityError'));
      }
      const dev = xrSystemState.device;
      return PromiseC.resolve(!!(dev && dev.connected && dev.supportedModes.includes(m)));
    }
    requestSession(mode, options = {}) {
      const m = String(mode);
      if (!SESSION_MODES.includes(m)) return PromiseC.reject(new TypeErrorC(`Invalid XRSessionMode '${m}'.`));
      const opts = (options && typeof options === 'object') ? options : {};
      const KNOWN_FEATURES = new SetC([
        'viewer', 'local', 'local-floor', 'bounded-floor', 'unbounded',
        'hit-test', 'anchors', 'depth-sensing', 'dom-overlay', 'light-estimation',
        'plane-detection', 'camera-access', 'hand-tracking', 'layers', 'secondary-views',
        'mesh-detection', 'front-facing',
      ]);
      const req = Array.isArray(opts.requiredFeatures) ? opts.requiredFeatures : [];
      const opt = Array.isArray(opts.optionalFeatures) ? opts.optionalFeatures : [];
      for (const raw of req) {
        if (typeof raw !== 'string' || !KNOWN_FEATURES.has(raw)) {
          return PromiseC.reject(dom(`Required feature '${String(raw)}' is not supported.`, 'NotSupportedError'));
        }
      }
      return native.whenActivated(() => {
      if (!native.xrSpatialTrackingAllowed() && (m !== 'inline' || req.some((f) => f !== 'viewer'))) {
        return PromiseC.reject(dom("XR spatial tracking is not allowed in this document.", 'NotSupportedError'));
      }
      const activated = native.hasActivation() || simulatedActivation;
      const needsActivation = m !== 'inline' || req.some((f) => f !== 'viewer') || opt.some((f) => f !== 'viewer');
      if (needsActivation && !activated) {
        return PromiseC.reject(dom("Failed to execute 'requestSession' on 'XRSystem': The requested session requires user activation.", 'SecurityError'));
      }
      if (m !== 'inline' && xrSystemState.activeImmersive) {
        return PromiseC.reject(dom("Failed to execute 'requestSession' on 'XRSystem': An active immersive session already exists.", 'InvalidStateError'));
      }
      const dev = xrSystemState.device;
      if (m !== 'inline' && (!dev || !dev.connected || !dev.supportedModes.includes(m))) {
        return PromiseC.reject(dom(`Session mode '${m}' is not supported.`, 'NotSupportedError'));
      }
      // Compute supported features
      const devFeats = (dev && dev.connected) ? dev.supportedFeatures : new SetC(['viewer']);
      const enabled = new SetC(['viewer']);
      if (m !== 'inline') enabled.add('local');
      for (const f of req) {
        if (f === 'viewer') continue;
        if (m === 'inline' && (f === 'bounded-floor' || f === 'unbounded' || f === 'hit-test' || f === 'anchors' || f === 'depth-sensing' || f === 'dom-overlay' || f === 'plane-detection' || f === 'light-estimation')) {
          return PromiseC.reject(dom(`Feature '${f}' is not supported for inline sessions.`, 'NotSupportedError'));
        }
        if (!devFeats.has(f) && !(f === 'local' && m !== 'inline')) {
          return PromiseC.reject(dom(`Required feature '${f}' is not supported.`, 'NotSupportedError'));
        }
        enabled.add(f);
      }
      for (const raw of opt) {
        if (typeof raw !== 'string' || !KNOWN_FEATURES.has(raw) || raw === 'viewer') continue;
        if (m === 'inline' && !activated) continue;
        if (m === 'inline' && (raw === 'bounded-floor' || raw === 'unbounded' || raw === 'hit-test' || raw === 'anchors' || raw === 'depth-sensing' || raw === 'dom-overlay' || raw === 'plane-detection' || raw === 'light-estimation')) continue;
        if (devFeats.has(raw) || (raw === 'local' && m !== 'inline')) enabled.add(raw);
      }
      // Depth sensing negotiation
      let depthUsage = null, depthDataFormat = null, depthType = null, matchDepthView = true;
      if (opts.depthSensing !== undefined) {
        const ds = opts.depthSensing;
        if (!ds || typeof ds !== 'object' || !Array.isArray(ds.usagePreference) || !Array.isArray(ds.dataFormatPreference)) {
          return PromiseC.reject(new TypeErrorC('depthSensing.usagePreference and depthSensing.dataFormatPreference are required.'));
        }
      }
      if (enabled.has('depth-sensing')) {
        const ds = opts.depthSensing;
        if (!ds || !Array.isArray(ds.usagePreference) || !Array.isArray(ds.dataFormatPreference)) {
          if (req.includes('depth-sensing')) return PromiseC.reject(new TypeErrorC('depthSensing options required.'));
          enabled.delete('depth-sensing');
        } else {
          const cfg = dev && dev.depthSensingConfiguration;
          const allowedUsages = (cfg && cfg.usagePreferences) || ['cpu-optimized', 'gpu-optimized'];
          const allowedFormats = (cfg && cfg.dataFormatPreferences) || ['luminance-alpha', 'float32'];
          depthUsage = ds.usagePreference.length === 0 ? allowedUsages[0] : (ds.usagePreference.find((u) => allowedUsages.includes(u)) || null);
          depthDataFormat = ds.dataFormatPreference.length === 0 ? allowedFormats[0] : (ds.dataFormatPreference.find((f) => allowedFormats.includes(f)) || null);
          if (!depthUsage || !depthDataFormat) {
            if (req.includes('depth-sensing')) return PromiseC.reject(dom('Depth sensing configuration not supported.', 'NotSupportedError'));
            enabled.delete('depth-sensing');
          }
          matchDepthView = ds.matchDepthView === undefined ? true : !!ds.matchDepthView;
          if (ds.depthTypeRequest && Array.isArray(ds.depthTypeRequest) && ds.depthTypeRequest.length) {
            const validTypes = (dev && dev.depthSupport && Array.isArray(dev.depthSupport.depthTypes))
              ? dev.depthSupport.depthTypes
              : ['raw', 'smooth'];
            const matched = ds.depthTypeRequest.find((t) => validTypes.includes(t));
            if (matched) depthType = matched;
          }
        }
      }
      // DOM Overlay negotiation
      let domOverlayState = null;
      let domOverlayRoot = null;
      if (enabled.has('dom-overlay')) {
        if (!opts.domOverlay || !opts.domOverlay.root) {
          if (req.includes('dom-overlay')) return PromiseC.reject(dom('domOverlay.root is required.', 'NotSupportedError'));
          enabled.delete('dom-overlay');
        } else {
          domOverlayState = new XRDOMOverlayState(token, 'screen');
          domOverlayRoot = opts.domOverlay.root;
          if (native.setDomOverlay) native.setDomOverlay(opts.domOverlay.root);
        }
      }
      if (needsActivation) native.consumeActivation();
      const inputList = [];
      const inputSources = new XRInputSourceArray(token, inputList);
      const blendMode = m === 'immersive-ar' ? ((dev && dev.environmentBlendMode) || 'alpha-blend') : 'opaque';
      const interactionMode = (dev && dev.interactionMode) || 'world-space';
      const renderState = new XRRenderState(token, {
        depthNear: 0.1, depthFar: 1000.0,
        inlineVerticalFieldOfView: m === 'inline' ? (MathC.PI * 0.5) : null,
        baseLayer: null, layers: [],
      });
      const ss = {
        mode: m, device: dev, ended: false, visibilityState: 'visible',
        frameRate: 60, supportedFrameRates: new Float32ArrayC([60]),
        renderState, pendingRenderState: null,
        inputList, inputSources,
        trackedSources: new XRInputSourceArray(token, []),
        requestedViewportScale: null,
        persistentAnchors: new MapC(), nextAnchorId: 0,
        environmentBlendMode: blendMode, interactionMode, domOverlayState, domOverlayRoot,
        enabledFeatures: enabled,
        depthUsage, depthDataFormat, depthType, matchDepthView, depthActive: enabled.has('depth-sensing'),
        refSpaces: new SetC(), rafCallbacks: new MapC(), nextRafId: 0,
        frameScheduled: false, frameTimer: null, inAnimFrame: false,
        hitTestSources: new SetC(), transientHitTestSources: new SetC(),
        anchors: new SetC(), planes: new SetC(), lightProbes: new SetC(),
        handlers: O.create(null),
      };
      const session = new XRSession(token, ss);
      if (m !== 'inline') xrSystemState.activeImmersive = session;
      else if (typeof document !== 'undefined' && document && document.addEventListener) {
        const onDocVis = () => {
          if (ss.ended) { document.removeEventListener('visibilitychange', onDocVis); return; }
          const nextVis = document.visibilityState === 'hidden' ? 'hidden' : 'visible';
          if (ss.visibilityState !== nextVis) {
            ss.visibilityState = nextVis;
            fire(session, new XRSessionEvent('visibilitychange', { session }));
            if (nextVis !== 'hidden') scheduleSessionFrame(session);
          }
        };
        document.addEventListener('visibilitychange', onDocVis);
      }
      // Attach any already-connected input sources
      if (dev) {
        for (const ctrl of dev.inputControllers) {
          if (ctrl.connected) {
            const src = ctrl._makeSourceForSession(session);
            inputList.push(src);
          }
        }
        if (dev.world && enabled.has('plane-detection')) dev._syncPlanesFromWorld(dev.world);
      }
      return PromiseC.resolve(session);
      });
    }
  }
  handler(XRSystem, 'devicechange', (o) => { if (o !== xrSingleton) throw new TypeErrorC('Illegal invocation'); return xrSystemState; });
  idl(XRSystem, 'XRSystem');

  for (const ctor of [
    XRSystem, XRSession, XRRenderState, XRFrame, XRSpace, XRReferenceSpace, XRBoundedReferenceSpace,
    XRView, XRViewport, XRPose, XRViewerPose, XRInputSource, XRInputSourceArray, XRLayer,
    XRCompositionLayer, XRProjectionLayer, XRQuadLayer, XRCylinderLayer, XREquirectLayer, XRCubeLayer,
    XRSubImage, XRWebGLSubImage, XRDepthInformation, XRCPUDepthInformation, XRWebGLDepthInformation, XRGPUDepthInformation,
    XRLightProbe, XRLightEstimate, XRAnchor, XRAnchorSet, XRPlane, XRPlaneSet,
    XRHitTestSource, XRTransientInputHitTestSource, XRHitTestResult, XRTransientInputHitTestResult,
    XRCamera, XRHand, XRJointSpace, XRJointPose, XRDOMOverlayState, XRPermissionStatus,
  ]) {
    O.defineProperty(ctor, 'length', { value: 0, configurable: true });
  }

  const xrSingleton = new XRSystem(token);

  return {
    xr: xrSingleton,
    createWebGLContext,
    transferWebGLPixels,
    XRSystem, XRSession, XRRenderState, XRFrame, XRSpace, XRReferenceSpace, XRBoundedReferenceSpace,
    XRView, XRViewport, XRRigidTransform, XRPose, XRViewerPose, XRInputSource, XRInputSourceArray,
    XRLayer, XRWebGLLayer, XRWebGLBinding, XRGPUBinding, XRSessionEvent, XRInputSourceEvent, XRInputSourcesChangeEvent,
    XRReferenceSpaceEvent, XRVisibilityMaskChangeEvent, XRLayerEvent, XRPermissionStatus,
    XRRay, XRHitTestSource, XRTransientInputHitTestSource, XRHitTestResult,
    XRTransientInputHitTestResult, XRAnchor, XRAnchorSet, XRPlane, XRPlaneSet, XRLightProbe, XRLightEstimate,
    XRDepthInformation, XRCPUDepthInformation, XRWebGLDepthInformation, XRGPUDepthInformation, XRCamera, XRHand, XRJointSpace,
    XRJointPose, XRCompositionLayer, XRProjectionLayer, XRQuadLayer, XRCylinderLayer, XREquirectLayer,
    XRCubeLayer, XRSubImage, XRWebGLSubImage, XRMediaBinding, XRMediaQuadLayer, XRMediaCylinderLayer,
    XRMediaEquirectLayer, XRDOMOverlayState,
    WebGLRenderingContext, WebGL2RenderingContext, WebGLObject, WebGLFramebuffer, WebGLTexture, WebGLRenderbuffer,
    WebGLBuffer, WebGLShader, WebGLProgram, WebGLUniformLocation, WebGLActiveInfo,
    WebGLShaderPrecisionFormat, WebGLContextEvent, WebGLQuery, WebGLSampler, WebGLSync,
    WebGLTransformFeedback, WebGLVertexArrayObject,
  };
});
