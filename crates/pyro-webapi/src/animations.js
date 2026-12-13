// Web Animations (https://drafts.csswg.org/web-animations-1/), made on a
// realm's first use. The script evaluates to a function of the engine's
// helpers (animations.rs) that returns the module object.
//
// Time comes from the page clock (`now`, the clock `performance.now()` and
// CDP virtual time use), and nothing ticks: an animation that is playing
// asks the engine for one timer at the moment it will finish, and a pending
// play or pause gets one task for its ready time. Pages without animations
// never make this module; animations that are idle, paused or finished
// cost nothing over time.
//
// Animated values reach the cascade through the engine: every change of an
// animation's state is reported to it (`report`, animation_frame.rs), which
// samples the keyframes into the layout engine's cascade at the time a
// layout, style read or capture happens. A CSSAnimation or CSSTransition is
// reported once script controls it (until then the engine's own timeline of
// the CSS animation or transition is the same). `commitStyles()` writes the
// animated values (computed here, see `animatedValues`) into the inline
// style.
(native => {
  'use strict';
  const { now, schedule: scheduleTask, cssName, report: reportState, reportKey } = native;
  // (Counts the tasks asked for, so that a pending task may join the one queued last only while no
  // other task was queued after it: the order of tasks stays as it was asked for.)
  let scheduled = 0;
  const schedule = (ms, fn) => { scheduled++; return scheduleTask(ms, fn); };
  const apply = Reflect.apply;
  const P = Promise;
  const promiseThen = P.prototype.then;
  const resolvedPromise = P.resolve();
  const microtask = fn => apply(promiseThen, resolvedPromise, [fn]);
  const ET = EventTarget;
  const Ev = Event;
  const addListener = ET.prototype.addEventListener;
  const dispatch = ET.prototype.dispatchEvent;
  const DOMEx = DOMException;
  const ElementProto = Element.prototype;
  const getter = (proto, name) => {
    const d = Object.getOwnPropertyDescriptor(proto, name);
    return d && d.get ? o => apply(d.get, o, []) : o => o[name];
  };
  const isConnected = getter(Node.prototype, 'isConnected');
  const getRootNode = Node.prototype.getRootNode;
  const contains = Node.prototype.contains;
  const comparePosition = Node.prototype.compareDocumentPosition;
  const htmlInlineStyle = getter(HTMLElement.prototype, 'style');
  const SVGElement_ = typeof SVGElement === 'function' ? SVGElement : null;
  const svgInlineStyle = SVGElement_ !== null ? getter(SVGElement_.prototype, 'style') : null;
  // The element's own `style` getter: HTMLElement's rejects an SVG element.
  const inlineStyle = el => (SVGElement_ !== null && el instanceof SVGElement_ ? svgInlineStyle : htmlInlineStyle)(el);
  const setProperty = CSSStyleDeclaration.prototype.setProperty;
  const getPropertyValue = CSSStyleDeclaration.prototype.getPropertyValue;
  const getPropertyPriority = CSSStyleDeclaration.prototype.getPropertyPriority;
  const cssTextDesc = Object.getOwnPropertyDescriptor(CSSStyleDeclaration.prototype, 'cssText');
  const ownerDocumentGetter = getter(Node.prototype, 'ownerDocument');
  const createElementNS = Document.prototype.createElementNS;
  const computedStyle = globalThis.getComputedStyle;
  // A computed style is its own `CSSStyleProperties` class, not a `CSSStyleDeclaration`: the
  // declaration's `getPropertyValue` is an illegal invocation on it. Taken from the first one
  // read (`underlying`).
  const getProto = Reflect.getPrototypeOf;
  let computedGetPropertyValue;
  // An element of any realm (another document's, an iframe's): its native `nodeType`.
  const nodeType = Object.getOwnPropertyDescriptor(Node.prototype, 'nodeType').get;
  const isElement = v => {
    if (v === null || typeof v !== 'object') return false;
    if (v instanceof Element) return true;
    try { return apply(nodeType, v, []) === 1; } catch (_) { return false; }
  };
  const isObject = v => v !== null && (typeof v === 'object' || typeof v === 'function');
  const illegal = () => new TypeError('Illegal constructor');
  const brand = (map, o, what) => {
    const st = map.get(o);
    if (!st) throw new TypeError(`Illegal invocation: not ${what}`);
    return st;
  };
  const invalidState = msg => new DOMEx(msg, 'InvalidStateError');
  const requestFrame = typeof globalThis.requestAnimationFrame === 'function' ? globalThis.requestAnimationFrame : null;
  const abortError = () => new DOMEx('The user aborted a request.', 'AbortError');

  // ----- timing functions ---------------------------------------------------

  const KEYWORDS = {
    linear: 'linear',
    ease: 'cubic-bezier(0.25, 0.1, 0.25, 1)',
    'ease-in': 'cubic-bezier(0.42, 0, 1, 1)',
    'ease-out': 'cubic-bezier(0, 0, 0.58, 1)',
    'ease-in-out': 'cubic-bezier(0.42, 0, 0.58, 1)',
    'step-start': 'steps(1, start)',
    'step-end': 'steps(1)',
  };
  const NUM = '\\s*([+-]?(?:\\d+\\.?\\d*|\\.\\d+)(?:e[+-]?\\d+)?)\\s*';
  const BEZIER = new RegExp(`^cubic-bezier\\(${NUM},${NUM},${NUM},${NUM}\\)$`, 'i');
  const STEPS = /^steps\(\s*([+-]?\d+)\s*(?:,\s*(jump-start|jump-end|jump-none|jump-both|start|end)\s*)?\)$/i;
  const fmt = n => String(Math.round(n * 1e6) / 1e6);

  function bezier(x1, y1, x2, y2) {
    const cx = 3 * x1, bx = 3 * (x2 - x1) - cx, ax = 1 - cx - bx;
    const cy = 3 * y1, by = 3 * (y2 - y1) - cy, ay = 1 - cy - by;
    const sx = t => ((ax * t + bx) * t + cx) * t;
    const sy = t => ((ay * t + by) * t + cy) * t;
    const dx = t => (3 * ax * t + 2 * bx) * t + cx;
    const solve = x => {
      let t = x;
      for (let i = 0; i < 8; i++) {
        const err = sx(t) - x;
        if (Math.abs(err) < 1e-7) return t;
        const d = dx(t);
        if (Math.abs(d) < 1e-6) break;
        t -= err / d;
      }
      let lo = 0, hi = 1;
      t = x;
      while (lo < hi) {
        const v = sx(t);
        if (Math.abs(v - x) < 1e-7) return t;
        if (x > v) lo = t; else hi = t;
        t = (hi - lo) / 2 + lo;
        if (hi - lo < 1e-9) break;
      }
      return t;
    };
    return x => {
      // Outside [0, 1]: the tangent at the nearer end.
      if (x < 0) {
        const slope = x1 > 0 ? y1 / x1 : (y1 === 0 && x2 > 0 ? y2 / x2 : 0);
        return slope * x;
      }
      if (x > 1) {
        const slope = x2 < 1 ? (y2 - 1) / (x2 - 1) : (y2 === 1 && x1 < 1 ? (y1 - 1) / (x1 - 1) : 0);
        return 1 + slope * (x - 1);
      }
      return sy(solve(x));
    };
  }

  function steps(n, pos) {
    return (x, before) => {
      let current = Math.floor(x * n);
      if (pos === 'jump-start' || pos === 'jump-both') current += 1;
      if (before && Math.floor(x * n) === x * n) current -= 1;
      if (x >= 0 && current < 0) current = 0;
      const jumps = pos === 'jump-none' ? n - 1 : pos === 'jump-both' ? n + 1 : n;
      if (x <= 1 && current > jumps) current = jumps;
      return current / jumps;
    };
  }

  function linearPoints(text) {
    const inner = text.slice(7, -1).trim();
    if (!inner) return null;
    const points = [];
    for (const part of inner.split(',')) {
      const m = /^\s*([+-]?(?:\d+\.?\d*|\.\d+)(?:e[+-]?\d+)?)((?:\s+[+-]?(?:\d+\.?\d*|\.\d+)%){0,2})\s*$/i.exec(part);
      if (!m) return null;
      const stops = m[2].trim() ? m[2].trim().split(/\s+/).map(s => parseFloat(s) / 100) : [];
      if (stops.length === 0) points.push({ y: +m[1], x: null });
      for (const x of stops) points.push({ y: +m[1], x });
    }
    if (points.length < 2) return null;
    if (points[0].x === null) points[0].x = 0;
    if (points[points.length - 1].x === null) points[points.length - 1].x = 1;
    let max = points[0].x;
    for (const p of points) { if (p.x !== null) { if (p.x < max) p.x = max; max = p.x; } }
    for (let i = 0; i < points.length; i++) {
      if (points[i].x !== null) continue;
      let j = i;
      while (points[j].x === null) j++;
      const a = points[i - 1].x, b = points[j].x;
      for (let k = i; k < j; k++) points[k].x = a + (b - a) * (k - i + 1) / (j - i + 1);
      i = j;
    }
    return points;
  }

  // An easing's canonical text and function; a TypeError for anything else.
  function parseEasing(value) {
    // CSS escapes in the keyword/function name ('Ease\2d in-out').
    // (A comment is a token separator, and one left open runs to the end: CSS Syntax 3 § 4.)
    const text = String(value).replace(/\/\*[\s\S]*?(?:\*\/|$)/g, ' ').trim().replace(/\\([0-9a-f]{1,6})[ \t\n\r\f]?|\\([^0-9a-f\n])/gi, (_, hex, ch) => {
      if (ch !== undefined) return ch;
      const cp = parseInt(hex, 16);
      return cp === 0 || cp > 0x10ffff || (cp >= 0xd800 && cp <= 0xdfff) ? '\ufffd' : String.fromCodePoint(cp);
    });
    const lower = text.toLowerCase();
    if (lower === 'linear') return { text: 'linear', fn: x => x };
    if (lower in KEYWORDS) {
      const parsed = parseEasing(KEYWORDS[lower]);
      // Chrome serializes the step keywords as their steps() equivalents.
      return { text: lower === 'step-start' || lower === 'step-end' ? parsed.text : lower, fn: parsed.fn };
    }
    let m = BEZIER.exec(text);
    if (m) {
      const [x1, y1, x2, y2] = m.slice(1).map(Number);
      if (x1 >= 0 && x1 <= 1 && x2 >= 0 && x2 <= 1) {
        return { text: `cubic-bezier(${x1}, ${y1}, ${x2}, ${y2})`, fn: bezier(x1, y1, x2, y2) };
      }
    }
    m = STEPS.exec(text);
    if (m) {
      const n = +m[1];
      let pos = (m[2] || 'end').toLowerCase();
      if (pos === 'start') pos = 'jump-start';
      if (pos === 'end') pos = 'jump-end';
      if (n >= 1 && !(pos === 'jump-none' && n < 2)) {
        const shown = pos === 'jump-end' ? `steps(${n})` : `steps(${n}, ${pos === 'jump-start' && /start\s*\)$/i.test(text) && !/jump/i.test(text) ? 'start' : pos})`;
        return { text: shown, fn: steps(n, pos) };
      }
    }
    if (/^linear\(.*\)$/i.test(text)) {
      const points = linearPoints(text);
      if (points) {
        const fn = x => {
          let i = 0;
          if (x <= points[0].x) i = 0;
          else if (x >= points[points.length - 1].x) i = points.length - 2;
          else while (i < points.length - 2 && !(x < points[i + 1].x)) i++;
          // The last point at an input wins (a step).
          if (x >= points[points.length - 1].x) return points[points.length - 1].y;
          const a = points[i], b = points[i + 1];
          if (b.x === a.x) return b.y;
          return a.y + (b.y - a.y) * (x - a.x) / (b.x - a.x);
        };
        return { text: `linear(${points.map(p => `${fmt(p.y)} ${fmt(p.x * 100)}%`).join(', ')})`, fn };
      }
    }
    throw new TypeError(`'${text}' is not a valid value for easing`);
  }
  const LINEAR = parseEasing('linear');

  // ----- timing -------------------------------------------------------------

  const FILLS = ['none', 'forwards', 'backwards', 'both', 'auto'];
  const DIRECTIONS = ['normal', 'reverse', 'alternate', 'alternate-reverse'];
  const toDouble = (v, what) => {
    const n = Number(v);
    if (!Number.isFinite(n)) throw new TypeError(`${what} must be a finite number`);
    return n;
  };

  // A CSSNumberish timing member: a percentage (progress-based timelines; a CSSUnitValue) or a
  // number of milliseconds. `pct` tells which, so getTiming() hands back what was set.
  const isPercentValue = v => typeof CSSUnitValue === 'function' && v instanceof CSSUnitValue && v.unit === 'percent';
  function timingNumber(v, what) {
    if (isPercentValue(v)) return { n: v.value, pct: true };
    return { n: toDouble(v, what), pct: false };
  }

  function defaultTiming() {
    return {
      delay: 0, endDelay: 0, fill: 'auto', iterationStart: 0, iterations: 1, duration: 'auto',
      direction: 'normal', easing: LINEAR,
    };
  }

  // Validates `input` (an EffectTiming dictionary or a duration) and merges
  // it into `timing` only when every member is valid.
  function updateTimingFrom(timing, input, allowNumber) {
    const next = { ...timing };
    if (allowNumber && !isObject(input)) {
      if (input === undefined) return timing;
      const n = Number(input);
      if (Number.isNaN(n) || n < 0) throw new TypeError('duration must be a non-negative number');
      next.duration = n;
      if (next.pct) next.pct = { ...next.pct, duration: false };
      return next;
    }
    if (input === undefined || input === null) return next;
    if (!isObject(input)) throw new TypeError('The provided value is not of type EffectTiming');
    const has = k => input[k] !== undefined;
    // Read in WebIDL dictionary (alphabetical) order.
    const pct = { ...(timing.pct || {}) };
    next.pct = pct;
    if (has('delay')) { const r = timingNumber(input.delay, 'delay'); next.delay = r.n; pct.delay = r.pct; }
    if (has('direction')) {
      const d = String(input.direction);
      if (!DIRECTIONS.includes(d)) throw new TypeError(`'${d}' is not a valid value for direction`);
      next.direction = d;
    }
    if (has('duration')) {
      const d = input.duration;
      pct.duration = false;
      if (isPercentValue(d)) {
        if (!(d.value >= 0)) throw new TypeError('duration must be a non-negative number');
        next.duration = d.value;
        pct.duration = true;
      } else if (typeof d === 'string') {
        if (d !== 'auto') throw new TypeError(`'${d}' is not a valid value for duration`);
        next.duration = 'auto';
      } else {
        const n = Number(d);
        if (Number.isNaN(n) || n < 0) throw new TypeError('duration must be a non-negative number');
        next.duration = n;
      }
    }
    if (has('easing')) next.easing = parseEasing(input.easing);
    if (has('endDelay')) { const r = timingNumber(input.endDelay, 'endDelay'); next.endDelay = r.n; pct.endDelay = r.pct; }
    if (has('fill')) {
      const f = String(input.fill);
      if (!FILLS.includes(f)) throw new TypeError(`'${f}' is not a valid value for fill`);
      next.fill = f;
    }
    if (has('iterationStart')) {
      const n = toDouble(input.iterationStart, 'iterationStart');
      if (n < 0) throw new TypeError('iterationStart must be non-negative');
      next.iterationStart = n;
    }
    if (has('iterations')) {
      const n = Number(input.iterations);
      if (Number.isNaN(n) || n < 0) throw new TypeError('iterations must be non-negative');
      next.iterations = n;
    }
    return next;
  }

  const iterationDuration = t => (t.duration === 'auto' ? 0 : t.duration);
  function activeDuration(t) {
    const d = iterationDuration(t);
    return d === 0 || t.iterations === 0 ? 0 : d * t.iterations;
  }
  const endTime = t => Math.max(t.delay + activeDuration(t) + t.endDelay, 0);

  // The effect's computed timing at `localTime` for playback `rate`.
  // (`bounds`: on a progress-based timeline, whether its scroll position is at the start and at the
  // end of its range, where the active interval's boundary on that side is inclusive: Web
  // Animations 2, "at progress timeline boundary".)
  function computeTiming(t, localTime, rate, bounds) {
    const active = activeDuration(t);
    const end = endTime(t);
    const fill = t.fill === 'auto' ? 'none' : t.fill;
    const out = { phase: 'none', activeTime: null, progress: null, currentIteration: null, end, active };
    if (localTime === null) return out;
    const backwards = rate < 0;
    const beforeActive = Math.max(Math.min(t.delay, end), 0);
    const activeAfter = Math.max(Math.min(t.delay + active, end), 0);
    const [atStart, atEnd] = bounds || [false, false];
    const at = (a, b) => (atStart || atEnd ? Math.abs(a - b) < 1e-5 : a === b);
    const atStartHit = atStart && at(localTime, beforeActive);
    const atEndHit = atEnd && at(localTime, activeAfter);
    if ((localTime < beforeActive && !atStartHit) || (backwards && at(localTime, beforeActive) && !atStart)) out.phase = 'before';
    else if ((localTime > activeAfter && !atEndHit) || (!backwards && at(localTime, activeAfter) && !atEnd)) out.phase = 'after';
    else out.phase = 'active';
    let activeTime = null;
    if (out.phase === 'before') {
      if (fill === 'backwards' || fill === 'both') activeTime = Math.max(localTime - t.delay, 0);
    } else if (out.phase === 'active') {
      activeTime = Math.max(Math.min(localTime - t.delay, active), 0);
    } else if (fill === 'forwards' || fill === 'both') {
      activeTime = Math.max(Math.min(localTime - t.delay, active), 0);
    }
    out.activeTime = activeTime;
    if (activeTime === null) return out;
    const duration = iterationDuration(t);
    let overall;
    if (duration === 0) overall = out.phase === 'before' ? t.iterationStart : t.iterationStart + t.iterations;
    else overall = activeTime / duration + t.iterationStart;
    let simple = overall === Infinity ? t.iterationStart % 1 : overall % 1;
    if (simple === 0 && (out.phase === 'active' || out.phase === 'after') && activeTime === active &&
        t.iterations !== 0 && overall !== 0) {
      simple = 1;
    }
    let iteration;
    if (out.phase === 'after' && t.iterations === Infinity) iteration = Infinity;
    else if (simple === 1) iteration = Math.floor(overall) - 1;
    else iteration = Math.floor(overall);
    out.currentIteration = iteration;
    let forwards = true;
    if (t.direction === 'reverse') forwards = false;
    else if (t.direction === 'alternate' || t.direction === 'alternate-reverse') {
      let d = iteration;
      if (t.direction === 'alternate-reverse') d += 1;
      forwards = d === Infinity || d % 2 === 0;
    }
    const directed = forwards ? simple : 1 - simple;
    out.directed = directed;
    let before = (out.phase === 'before' && !backwards) || (out.phase === 'after' && backwards);
    // The limit side follows the current direction: when the directed progress runs backwards the
    // before/after phases approach from the other side.
    if (!forwards && out.phase !== 'active') before = !before;
    out.before = before;
    out.progress = t.easing.fn(directed, before);
    return out;
  }

  // ----- keyframes ----------------------------------------------------------

  const COMPOSITES = ['replace', 'add', 'accumulate'];
  // IterationCompositeOperation (Web Animations 2): `add` is a composite operation only.
  const ITERATION_COMPOSITES = ['replace', 'accumulate'];
  // Properties no animation type is defined for (CSS Animations / Transitions, contain, writing
  // mode and the like): members naming them are not read when processing keyframes.
  const NOT_ANIMATABLE = /^(?:animation|transition|scroll-timeline|view-timeline|timeline-scope)(?:-|$)|^(?:contain|direction|text-combine-upright|text-orientation|unicode-bidi|will-change|writing-mode)$/;

  // A keyframe member name to its CSS property, or null for anything that is
  // not an animatable property.
  function propertyOf(member) {
    if (member === 'offset' || member === 'easing' || member === 'composite') return null;
    if (member === 'cssFloat') return 'float';
    if (member === 'cssOffset') return 'offset';
    if (member === 'float' || member === 'offset') return null;
    if (member.startsWith('--')) return member;
    if (/[A-Z]/.test(member[0]) || member.includes('-')) return null;
    const name = cssName(member);
    return name !== null && NOT_ANIMATABLE.test(name) ? null : name;
  }
  function stringValue(v) {
    if (typeof v === 'symbol') throw new TypeError('Cannot convert a Symbol value to a string');
    return String(v);
  }
  // A keyframe offset at a position of a timeline range (`cover 25%`, Scroll-driven Animations 1
  // "named range keyframes"): `{rangeName, pct}`; its computed offset depends on the animation's
  // timeline (`frameOffset`).
  const KEYFRAME_RANGE_NAMES = ['cover', 'contain', 'entry', 'exit', 'entry-crossing', 'exit-crossing'];
  const isRangeOffset = v => v !== null && typeof v === 'object' && typeof v.rangeName === 'string';
  const NUMBER_TEXT = '[+-]?(?:\\d+\\.?\\d*|\\.\\d+)(?:e[+-]?\\d+)?';
  const RANGE_TEXT = new RegExp(`^(${KEYFRAME_RANGE_NAMES.join('|')})\\s+(${NUMBER_TEXT})%$`, 'i');
  const PERCENT_TEXT = new RegExp(`^(${NUMBER_TEXT})%$`, 'i');
  // `calc()` of numbers and percentages joined by + and -: its number.
  function calcOffset(text) {
    const m = /^calc\((.*)\)$/i.exec(text);
    if (!m) return null;
    const re = new RegExp(`\\s*([+-])?\\s*(${NUMBER_TEXT})(%?)\\s*`, 'iy');
    let sum = 0, at = 0, first = true;
    while (at < m[1].length) {
      re.lastIndex = at;
      const t = re.exec(m[1]);
      if (!t || (!first && !t[1])) return null;
      const value = Number(t[2]) / (t[3] ? 100 : 1);
      sum += t[1] === '-' ? -value : value;
      at = re.lastIndex;
      first = false;
    }
    return first ? null : sum;
  }
  const offsetValue = v => {
    if (v === null || v === undefined) return null;
    if (isObject(v) && !(typeof CSSUnitValue === 'function' && v instanceof CSSUnitValue)) {
      // A TimelineRangeOffset dictionary `{rangeName, offset}`.
      if (!('rangeName' in v)) {
        const n = Number(v);
        if (!Number.isFinite(n)) throw new TypeError('offset must be a finite number');
        if (n < 0 || n > 1) throw new TypeError('Offsets must be null or in the range [0,1]');
        return n;
      }
      const rangeName = String(v.rangeName), offset = v.offset;
      if (!KEYFRAME_RANGE_NAMES.includes(rangeName)) throw new TypeError(`'${rangeName}' is not a valid timeline range name`);
      if (!isPercentValue(offset)) throw new TypeError('A timeline range offset must be a percentage');
      return { rangeName, pct: offset.value };
    }
    if (typeof v === 'string') {
      const text = v.trim();
      let m = RANGE_TEXT.exec(text);
      if (m) return { rangeName: m[1].toLowerCase(), pct: Number(m[2]) };
      // (A string is a <number>, a <percentage> or a calc() of them.)
      const n = PERCENT_TEXT.test(text) ? parseFloat(text) / 100 : calcOffset(text);
      if (n !== null) {
        if (n < 0 || n > 1) throw new TypeError('Offsets must be null or in the range [0,1]');
        return n;
      }
      if (/[^\d\s.eE+-]/.test(text) || text === '') throw new TypeError('offset must be a finite number');
    }
    if (typeof CSSUnitValue === 'function' && v instanceof CSSUnitValue) {
      if (v.unit !== 'number' && v.unit !== 'percent') throw new TypeError('offset must be a number or a percentage');
      v = v.unit === 'percent' ? v.value / 100 : v.value;
    }
    const n = Number(v);
    if (!Number.isFinite(n)) throw new TypeError('offset must be a finite number');
    if (n < 0 || n > 1) throw new TypeError('Offsets must be null or in the range [0,1]');
    return n;
  };
  const compositeValue = v => {
    if (v === undefined || v === 'auto') return 'auto';
    const s = String(v);
    if (!COMPOSITES.includes(s)) throw new TypeError(`'${s}' is not a valid value for composite`);
    return s;
  };

  // The property members of a keyframe object, in Unicode code point order of
  // their CSS names (as Chrome reads them).
  function keyframeDeclarationText(values) {
    if (values.size <= 1) {
      let text = '';
      for (const { prop, value } of values.values()) text += `${prop}: ${value}; `;
      return text;
    }
    const ordered = [...values.values()].sort(
      (a, b) => native.keyframePriority(a.prop) - native.keyframePriority(b.prop)
    );
    let text = '';
    for (const { prop, value } of ordered) text += `${prop}: ${value}; `;
    return text;
  }

  function propertyMembers(obj) {
    const out = [];
    for (const key of Object.keys(obj)) {
      const prop = propertyOf(key);
      if (prop) out.push({ key, prop });
    }
    out.sort((a, b) => (a.prop < b.prop ? -1 : a.prop > b.prop ? 1 : 0));
    return out;
  }

  // "Process a keyframes argument": the keyframes as
  // `{offset, easing, composite, values: Map(member -> {prop, value})}`.
  function processKeyframes(input) {
    if (input === null || input === undefined) return [];
    if (!isObject(input)) throw new TypeError('Keyframes must be an object or an array');
    const iterator = input[Symbol.iterator];
    let frames = [];
    let easingError = null;
    if (iterator !== undefined && iterator !== null) {
      if (typeof iterator !== 'function') throw new TypeError('@@iterator is not callable');
      for (const kf of { [Symbol.iterator]: () => apply(iterator, input, []) }) {
        if (kf !== null && kf !== undefined && !isObject(kf)) {
          throw new TypeError('Keyframes must be objects');
        }
        const obj = kf || {};
        const values = new Map();
        // Dictionary members are read in lexicographic order: composite, easing, offset.
        const composite = compositeValue(obj.composite);
        // An invalid easing is reported only after every keyframe and property was read.
        let easing = LINEAR;
        try { const rawEasing = obj.easing; easing = parseEasing(rawEasing === undefined ? 'linear' : rawEasing); } catch (e) { easingError ??= e; }
        const offset = offsetValue(obj.offset);
        for (const { key, prop } of propertyMembers(obj)) {
          values.set(key, { prop, value: stringValue(obj[key]) });
        }
        frames.push({ offset, easing, composite, values });
      }
      if (easingError !== null) throw easingError;
      let last = -Infinity;
      for (const f of frames) {
        if (f.offset === null || isRangeOffset(f.offset)) continue;
        if (f.offset < last) throw new TypeError('Offsets must be monotonically non-decreasing');
        last = f.offset;
      }
    } else {
      // A property-indexed keyframe.
      const list = v => (isObject(v) && typeof v[Symbol.iterator] === 'function' ? Array.from(v) : [v]);
      const rawComposite = input.composite, rawEasing = input.easing, rawOffset = input.offset;
      const byOffset = new Map();
      for (const { key, prop } of propertyMembers(input)) {
        const values = list(input[key]).map(stringValue);
        values.forEach((value, i) => {
          const offset = values.length === 1 ? 1 : i / (values.length - 1);
          if (!byOffset.has(offset)) byOffset.set(offset, new Map());
          byOffset.get(offset).set(key, { prop, value });
        });
      }
      const offsets = [...byOffset.keys()].sort((a, b) => a - b);
      frames = offsets.map(o => ({ offset: null, computed: o, easing: LINEAR, composite: 'auto', values: byOffset.get(o) }));
      const offsetList = rawOffset === undefined ? [] : list(rawOffset).map(offsetValue);
      offsetList.slice(0, frames.length).forEach((o, i) => { frames[i].offset = o; });
      let lastO = -Infinity;
      for (const f of frames) {
        if (f.offset === null || isRangeOffset(f.offset)) continue;
        if (f.offset < lastO) throw new TypeError('Offsets must be monotonically non-decreasing');
        lastO = f.offset;
      }
      const easings = rawEasing === undefined ? [] : list(rawEasing).map(parseEasing);
      if (easings.length) frames.forEach((f, i) => { f.easing = easings[i % easings.length]; });
      const composites = rawComposite === undefined ? [] : list(rawComposite).map(compositeValue);
      if (composites.length) frames.forEach((f, i) => { f.composite = composites[i % composites.length]; });
      // Without offsets, each keyframe stays where its properties' own
      // lists put it.
      if (offsetList.length === 0) frames.forEach(f => { f.implicit = f.computed; });
    }
    computeOffsets(frames);
    return frames;
  }

  function computeOffsets(allFrames) {
    allFrames.forEach(f => { f.computed = isRangeOffset(f.offset) ? null : f.offset; });
    if (allFrames.length === 0) return;
    if (allFrames.every(f => f.implicit !== undefined && f.offset === null)) {
      allFrames.forEach(f => { f.computed = f.implicit; });
      return;
    }
    // The keyframes at timeline range offsets take no part in spreading the others' offsets (their
    // own depend on the animation's timeline: `frameOffset`).
    const frames = allFrames.filter(f => !isRangeOffset(f.offset));
    if (frames.length === 0) return;
    if (frames.length > 1 && frames[0].computed === null) frames[0].computed = 0;
    if (frames[frames.length - 1].computed === null) frames[frames.length - 1].computed = 1;
    for (let i = 0; i < frames.length; i++) {
      if (frames[i].computed !== null) continue;
      let j = i;
      while (frames[j].computed === null) j++;
      const a = frames[i - 1].computed, b = frames[j].computed;
      for (let k = i; k < j; k++) frames[k].computed = a + (b - a) * (k - i + 1) / (j - i + 1);
      i = j;
    }
  }

  // A frame's computed offset for `effect`: a timeline range offset resolves against the
  // animation's view timeline and attachment range (a fraction of it, outside 0..1 for positions
  // beyond it); null when it cannot (no such timeline, inactive, a zero-length range).
  function frameOffset(effect, f) {
    if (!isRangeOffset(f.offset)) return f.computed;
    return rangeFrameOffset(effect, f.offset.rangeName, f.offset.pct);
  }
  // [frameOffset] of a keyframe at `pct`% of the range `rangeName`. A zero-length attachment range
  // leaves the offset unresolved (NaN), not infinite; an inactive timeline, or none, null. A scroll
  // timeline has the one range `cover`: its whole.
  function rangeFrameOffset(effect, rangeName, pct) {
    const anim = effect.animation;
    if (!anim || !progressBased(anim)) return null;
    const st = timelines.get(anim.timeline);
    if (st.subject === null && rangeName !== 'cover') return null;
    const bounds = rangeOffsets(anim);
    const at = rangeBoundary(st, rangeName, pct);
    if (bounds === null || at === null) return null;
    if (!(bounds[1] > bounds[0])) return NaN;
    return (at - bounds[0]) / (bounds[1] - bounds[0]);
  }
  // The frames of `effect` with their computed offsets, in offset order, without the ones that
  // have none (a range offset the effect's timeline cannot resolve).
  function sampledFrames(effect) {
    if (!effect.frames.some(f => isRangeOffset(f.offset))) return effect.frames.map(f => ({ frame: f, offset: f.computed }));
    return effect.frames.map(f => ({ frame: f, offset: frameOffset(effect, f) })).filter(x => x.offset !== null && !Number.isNaN(x.offset))
      .sort((a, b) => a.offset - b.offset);
  }

  // ----- interpolation ------------------------------------------------------

  const NUMBER = /[+-]?(?:\d+\.?\d*|\.\d+)(?:e[+-]?\d+)?/gi;
  // Values whose text matches but for their numbers interpolate number by
  // number (lengths of one unit, opacity, transform functions, rgb()); any
  // other pair is discrete, flipping at the midpoint.
  function interpolate(from, to, p, prop) {
    if (p === 0) return from;
    if (p === 1) return to;
    if (prop === 'visibility') {
      if (from === 'visible' || to === 'visible') return p <= 0 ? from : p >= 1 ? to : 'visible';
    }
    const a = from.match(NUMBER) || [], b = to.match(NUMBER) || [];
    if (a.length && a.length === b.length && from.replace(NUMBER, '#') === to.replace(NUMBER, '#')) {
      let i = 0;
      return from.replace(NUMBER, () => {
        const x = +a[i], y = +b[i];
        i++;
        return fmt(x + (y - x) * p);
      });
    }
    return p < 0.5 ? from : to;
  }

  function underlying(target, prop) {
    try {
      const cs = computedStyle(target);
      if (computedGetPropertyValue === undefined) computedGetPropertyValue = getProto(cs).getPropertyValue;
      return apply(computedGetPropertyValue, cs, [prop]);
    } catch {
      return '';
    }
  }

  // The animated value of each property of `effect` at its current progress:
  // Map(prop -> value). Empty when the effect is not in effect.
  function animatedValues(effect) {
    const out = new Map();
    const timing = computedTimingOf(effect);
    if (timing.progress === null || !effect.target) return out;
    const p = timing.progress;
    const props = new Map();
    for (const { frame: f, offset } of sampledFrames(effect)) {
      for (const { prop, value } of f.values.values()) {
        if (!props.has(prop)) props.set(prop, []);
        props.get(prop).push({ offset, value, easing: f.easing });
      }
    }
    for (const [prop, frames] of props) {
      let list = frames;
      const base = () => underlying(effect.target, prop);
      if (!list.some(f => f.offset === 0)) list = [...list.filter(f => f.offset < 0), { offset: 0, value: base(), easing: LINEAR }, ...list.filter(f => f.offset >= 0)];
      if (!list.some(f => f.offset === 1)) list = [...list.filter(f => f.offset <= 1), { offset: 1, value: base(), easing: LINEAR }, ...list.filter(f => f.offset > 1)];
      let start, end;
      if (p < 0 && list.filter(f => f.offset === 0).length > 1) {
        start = end = list.find(f => f.offset === 0);
      } else if (p >= 1 && list.filter(f => f.offset === 1).length > 1) {
        start = end = list.filter(f => f.offset === 1).pop();
      } else {
        let i = 0;
        if (p >= 1) i = list.length - 2;
        else {
          for (let k = 0; k < list.length - 1; k++) {
            if (list[k].offset <= p && list[k + 1].offset > p) { i = k; break; }
            if (p < 0) { i = 0; break; }
          }
        }
        start = list[i];
        end = list[i + 1];
      }
      if (start === end) {
        out.set(prop, start.value);
        continue;
      }
      const span = end.offset - start.offset;
      const local = span === 0 ? 0 : (p - start.offset) / span;
      out.set(prop, interpolate(start.value, end.value, start.easing.fn(local, timing.before === true), prop));
    }
    return out;
  }

  // ----- timelines ----------------------------------------------------------

  const timelines = new WeakMap();
  class AnimationTimeline {
    constructor() { throw illegal(); }
    get currentTime() {
      const st = brand(timelines, this, 'an AnimationTimeline');
      if (st.inactive) return null;
      return now() - st.origin;
    }
    // A time-based timeline has no fixed duration (progress timelines override this).
    get duration() {
      brand(timelines, this, 'an AnimationTimeline');
      return null;
    }
    play(effect = null) {
      brand(timelines, this, 'an AnimationTimeline');
      const anim = new Animation(effect, this);
      anim.play();
      return anim;
    }
    getCurrentTime(rangeName) {
      const st = brand(timelines, this, 'an AnimationTimeline');
      if (rangeName === undefined) return this.currentTime;
      if (!st.scroll) return null;
      const name = String(rangeName);
      if (!RANGE_NAMES.includes(name)) return null;
      const state = stateOf(st);
      if (state === null) return null;
      if (!st.view) {
        if (name !== 'cover' && name !== 'scroll') return null;
        const [pos, start, end] = state;
        return end > start ? percent((pos - start) / (end - start) * 100) : null;
      }
      const [pos, start, end, scroller, c0, c1, size] = state;
      if (!(end > start)) return null;
      if (name === 'scroll') {
        const sc = timelineState(scroller, null, AXES.indexOf(st.axis), 0, 0, 0, 0, 0);
        if (sc === null || !(sc[2] > sc[1])) return null;
        return percent((sc[0] - sc[1]) / (sc[2] - sc[1]) * 100);
      }
      const entryCrossEnd = start + size;
      const exitCrossStart = c0 + c1 - entryCrossEnd;
      const named = {
        cover: [start, end], contain: [c0, c1], entry: [start, c0], exit: [c1, end],
        'entry-crossing': [start, entryCrossEnd], 'exit-crossing': [exitCrossStart, end],
      };
      const [lo, hi] = named[name];
      return hi > lo ? percent((pos - lo) / (hi - lo) * 100) : null;
    }
  }
  class DocumentTimeline extends AnimationTimeline {
    constructor(options = {}) {
      // AnimationTimeline's constructor is not callable: skip it.
      const self = Reflect.construct(Object, [], new.target);
      let origin = 0;
      if (options !== undefined && options !== null) {
        if (!isObject(options)) throw new TypeError('The provided value is not of type DocumentTimelineOptions');
        if (options.originTime !== undefined) origin = toDouble(options.originTime, 'originTime');
      }
      timelines.set(self, { origin, inactive: false });
      return self;
    }
  }
  Object.defineProperty(AnimationTimeline.prototype, Symbol.toStringTag, { value: 'AnimationTimeline', configurable: true });
  Object.defineProperty(DocumentTimeline.prototype, Symbol.toStringTag, { value: 'DocumentTimeline', configurable: true });
  const documentTimeline = new DocumentTimeline();
  const inactiveTimeline = () => {
    const tl = new DocumentTimeline();
    timelines.get(tl).inactive = true;
    return tl;
  };
  const timelineStateOf = tl => {
    if (tl === null || tl === undefined) return null;
    const st = timelines.get(tl);
    if (st !== undefined) return st;
    if (!isObject(tl)) return null;
    const info = native.timelineInfo(tl);
    if (typeof info === 'number') return { origin: info };
    if (info === true) return { scroll: true };
    return null;
  };
  // (A scroll or view progress timeline's time is a percentage: animations on one stay unresolved
  // for now.)
  const timelineTime = tl => {
    if (tl === null) return null;
    const st = timelineStateOf(tl);
    if (!st || !st.scroll) return tl.currentTime;
    // A scroll or view progress timeline's time: a percentage (the times of animations on it
    // are percentages too, Web Animations 2 "progress-based timelines").
    const t = tl.currentTime;
    return t === null ? null : t.value;
  };
  const progressBased = a => a.timeline !== null && timelineStateOf(a.timeline)?.scroll === true;
  // ----- scroll and view progress timelines (Scroll-driven Animations 1) ----

  // A timeline's times are percentages (`CSSUnitValue`s, CSS Typed OM). The scroll position
  // and the subject's place in its scrollport come from the engine's last layout
  // (`timelineState`). Animations do not run on these timelines yet (their time stays
  // unresolved, as on an inactive timeline); CSS animations with `animation-timeline` are
  // driven by the engine.
  const { timelineState, pushScroll, timelineEpoch, namedTimeline } = native;
  const AXES = ['block', 'inline', 'x', 'y'];
  const percent = v => new CSSUnitValue(v, 'percent');
  const pxValue = v => new CSSUnitValue(v, 'px');
  const scrollingElement = () => document.scrollingElement;
  const isScrollTimelineState = st => st && st.scroll === true;
  function axisOf(options, what) {
    const raw = isObject(options) ? (options.axis !== undefined ? options.axis : options.orientation) : undefined;
    if (raw === undefined) return 'block';
    const axis = String(raw);
    if (!AXES.includes(axis)) {
      throw new TypeError(`Failed to construct '${what}': The provided value '${axis}' is not a valid enum value of type ScrollAxis.`);
    }
    return axis;
  }
  // One inset: 'auto', a length or a percentage (a CSSNumericValue or its text): [kind, value]
  // with kind 0 auto, 1 px, 2 fraction of the scrollport.
  function insetPart(v) {
    if (v === undefined || v === null) return [0, 0];
    if (typeof v === 'string') {
      const t = v.trim().toLowerCase();
      if (t === 'auto') return [0, 0];
      let m = /^([+-]?(?:\d+\.?\d*|\.\d+)(?:e[+-]?\d+)?)(px|%)$/.exec(t);
      if (m) return m[2] === 'px' ? [1, Number(m[1])] : [2, Number(m[1]) / 100];
      if (/^[+-]?0$/.test(t)) return [1, 0];
      throw new TypeError(`'${v}' is not a valid inset`);
    }
    if (typeof CSSUnitValue === 'function' && v instanceof CSSUnitValue) {
      if (v.unit === 'px') return [1, v.value];
      if (v.unit === 'percent') return [2, v.value / 100];
      if (v.unit === 'number' && v.value === 0) return [1, 0];
    }
    if (typeof CSSKeywordValue === 'function' && v instanceof CSSKeywordValue && v.value === 'auto') return [0, 0];
    // A math value of one unit type (`new CSSMathNegate(CSS.px(144))`): its px or percent sum.
    if (typeof CSSNumericValue === 'function' && v instanceof CSSNumericValue) {
      try { return [1, v.to('px').value]; } catch { /* not a length */ }
      try { return [2, v.to('percent').value / 100]; } catch { /* not a percentage */ }
    }
    throw new TypeError('Invalid inset');
  }
  function insetOf(options) {
    if (!isObject(options) || options.inset === undefined) return [[0, 0], [0, 0]];
    const inset = options.inset;
    if (typeof inset === 'string') {
      const parts = inset.trim().split(/\s+/).filter(Boolean);
      if (parts.length < 1 || parts.length > 2) throw new TypeError('Invalid inset');
      const start = insetPart(parts[0]);
      return [start, parts.length > 1 ? insetPart(parts[1]) : start];
    }
    if (Array.isArray(inset)) {
      if (inset.length < 1 || inset.length > 2) throw new TypeError('Invalid inset');
      const start = insetPart(inset[0]);
      return [start, inset.length > 1 ? insetPart(inset[1]) : start];
    }
    // A single numeric or keyword value (`inset: CSS.px(10)`, `new CSSMathNegate(CSS.px(144))`) is
    // both insets (`insetPart` rejects anything else).
    const both = insetPart(inset);
    return [both, both];
  }
  function stateOf(st) {
    const [[sk, sv], [ek, ev]] = st.inset;
    if (st.subject === null && st.source === null) return null;
    return timelineState(st.subject === null ? st.source : null, st.subject, AXES.indexOf(st.axis) + (st.nearest ? 4 : 0), sk, sv, ek, ev, st.subjectPseudo || 0);
  }
  // ----- animation ranges (rangeStart / rangeEnd) -------------------------

  const RANGE_NAMES = ['cover', 'contain', 'entry', 'exit', 'entry-crossing', 'exit-crossing', 'scroll'];
  // A range boundary: 'normal', or { rangeName (null: none), offset: [value, unit] } with unit
  // 'percent' or 'px'.
  const ABS_PX = { px: 1, in: 96, cm: 96 / 2.54, mm: 96 / 25.4, q: 96 / 101.6, pt: 96 / 72, pc: 96 / 6 };
  const numericOffset = val => {
    if (typeof CSSUnitValue === 'function' && val instanceof CSSUnitValue) {
      if (val.unit === 'percent') return [val.value, 'percent'];
      try { return [val.toSum('px').values[0].value, 'px']; } catch { return null; }
    }
    if (typeof CSSNumericValue === 'function' && val instanceof CSSNumericValue) {
      try {
        const sum = val.toSum('percent', 'px');
        return [sum.values[0].value, 'calc', sum.values[1].value];
      } catch { return null; }
    }
    return null;
  };
  function parseRange(v, isEnd, what) {
    const dflt = isEnd ? [100, 'percent'] : [0, 'percent'];
    if (v === undefined || v === null) return 'normal';
    const lp = (t, depth = 0) => {
      const m = /^([+-]?(?:\d+\.?\d*|\.\d+)(?:e[+-]?\d+)?)(%|px|in|cm|mm|q|pt|pc)$/i.exec(t);
      if (m) {
        const u = m[2].toLowerCase();
        return u === '%' ? [Number(m[1]), 'percent'] : [Number(m[1]) * ABS_PX[u], 'px'];
      }
      if (/^[+-]?0$/.test(t)) return [0, 'px'];
      // A sum of terms in percent and/or px (`calc(60% + 40%)` or `calc(10px + 10%)`).
      const calc = /^calc\((.*)\)$/i.exec(t);
      if (calc) {
        const terms = calc[1].trim().replace(/\s+([+-])\s+/g, ' $1 ').split(/\s+(?=[+-] )/);
        let pct = 0, px = 0, hasPct = false, hasPx = false;
        let ok = true;
        for (const term of terms) {
          const sign = term.startsWith('- ') ? -1 : 1;
          const one = lp(term.replace(/^[+-] /, ''), depth + 1);
          if (one === null) { ok = false; break; }
          if (one[1] === 'percent') { pct += sign * one[0]; hasPct = true; }
          else if (one[1] === 'px') { px += sign * one[0]; hasPx = true; }
          else if (one[1] === 'calc') { pct += sign * one[0]; px += sign * one[2]; hasPct = true; hasPx = true; }
          else { ok = false; break; }
        }
        if (ok) {
          if (hasPct && hasPx) return [pct, 'calc', px];
          if (hasPct) return [pct, 'percent'];
          if (hasPx) return [px, 'px'];
        }
        if (depth === 0 && !/\d\s*(?:em|rem|ex|rex|cap|rcap|ch|rch|ic|ric|lh|rlh|vw|vh|vi|vb|vmin|vmax|svw|svh|svi|svb|svmin|svmax|lvw|lvh|lvi|lvb|lvmin|lvmax|dvw|dvh|dvi|dvb|dvmin|dvmax|cq[whib]|cqmin|cqmax)\b/i.test(t)) {
          const simplified = native.keyframeValue('margin-left', t);
          if (simplified !== null) return lp(simplified.toLowerCase(), 1);
        }
        return null;
      }
      return null;
    };
    if (typeof v === 'string') {
      const t = v.trim().toLowerCase();
      if (t === 'normal') return 'normal';
      const calcRange = /^(?:([a-z-]+)\s+)?(calc\(.*\))$/.exec(t);
      if (calcRange && (calcRange[1] === undefined || RANGE_NAMES.includes(calcRange[1]))) {
        const o = lp(calcRange[2]);
        if (o) return { rangeName: calcRange[1] === undefined ? null : calcRange[1], offset: o };
      }
      const parts = t.split(/\s+/);
      if (parts.length === 1) {
        if (RANGE_NAMES.includes(parts[0])) return { rangeName: parts[0], offset: dflt };
        const o = lp(parts[0]);
        if (o) return { rangeName: null, offset: o };
      } else if (parts.length === 2 && RANGE_NAMES.includes(parts[0])) {
        const o = lp(parts[1]);
        if (o) return { rangeName: parts[0], offset: o };
      }
      throw new TypeError(`Failed to set the '${what}' property: '${v}' is not a valid timeline range`);
    }
    if (typeof CSSNumericValue === 'function' && v instanceof CSSNumericValue) {
      const o = numericOffset(v);
      if (o) return { rangeName: null, offset: o };
      throw new TypeError(`Failed to set the '${what}' property: invalid unit`);
    }
    if (isObject(v)) {
      const name = v.rangeName === undefined || v.rangeName === null ? null : String(v.rangeName);
      if (name !== null && !RANGE_NAMES.includes(name)) throw new TypeError(`'${name}' is not a valid timeline range name`);
      let offset = dflt;
      if (v.offset !== undefined) {
        const o = numericOffset(v.offset);
        if (o) offset = o;
        else throw new TypeError('Invalid range offset');
      }
      return { rangeName: name, offset };
    }
    throw new TypeError(`Failed to set the '${what}' property: invalid timeline range`);
  }
  function rangeValue(r) {
    if (r === 'normal') return 'normal';
    if (r.offset[1] === 'calc' && typeof CSSMathSum === 'function') {
      return { rangeName: r.rangeName, offset: new CSSMathSum(new CSSUnitValue(r.offset[0], 'percent'), new CSSUnitValue(r.offset[2], 'px')) };
    }
    return { rangeName: r.rangeName, offset: new CSSUnitValue(r.offset[0], r.offset[1]) };
  }
  // The animation's attachment range as percentages of its progress-based timeline ([start, end];
  // [0, 100] for 'normal'); null while the timeline is inactive.
  // The place of `pct`% of the named range `rangeName` of view timeline `st`, in percent of the
  // timeline (0: cover start); null while it is inactive.
  function rangeBoundary(st, rangeName, pct) {
    const state = stateOf(st);
    if (state === null) return null;
    const [, start, end, , c0, c1, size] = state;
    const length = end - start;
    if (!(length > 0)) return null;
    // `size` is `entry-crossing` span (`b - a`), and `{c0, c1}` is `{b, c}` (order swapped when
    // subject > port), so `exit-crossing` starts at `c = c0 + c1 - b` even for sticky subjects
    // whose entry-crossing and exit-crossing spans differ.
    const entryCrossEnd = start + size;
    const exitCrossStart = c0 + c1 - entryCrossEnd;
    const named = {
      cover: [start, end], contain: [c0, c1], entry: [start, c0], exit: [c1, end],
      'entry-crossing': [start, entryCrossEnd], 'exit-crossing': [exitCrossStart, end],
    };
    const [lo, hi] = named[rangeName];
    return (lo + (hi - lo) * pct / 100 - start) / length * 100;
  }
  function rangeOffsets(a) {
    const st = timelines.get(a.timeline);
    const rs = a.rangeStart === undefined ? 'normal' : a.rangeStart;
    const re = a.rangeEnd === undefined ? 'normal' : a.rangeEnd;
    if (rs === 'normal' && re === 'normal') return [0, 100];
    const state = stateOf(st);
    if (state === null) return null;
    const [, start, end, , c0, c1, size] = state;
    const length = end - start;
    if (!(length > 0)) return [0, 100];
    const entryCrossEnd = start + size;
    const exitCrossStart = c0 + c1 - entryCrossEnd;
    let scrollRange = [start, end];
    if (st.subject !== null && (rs.rangeName === 'scroll' || re.rangeName === 'scroll')) {
      const sc = timelineState(state[3], null, AXES.indexOf(st.axis), 0, 0, 0, 0, 0);
      if (sc !== null) scrollRange = [sc[1], sc[2]];
    }
    const named = {
      cover: [start, end], contain: [c0, c1], entry: [start, c0], exit: [c1, end],
      'entry-crossing': [start, entryCrossEnd], 'exit-crossing': [exitCrossStart, end], scroll: scrollRange,
    };
    let zoomVal = null;
    const zoomTarget = a.rangeTarget || a.cssOwner || (a.effect && a.effect.target) || state[3] || null;
    const zoom = () => (zoomVal === null ? (zoomVal = zoomTarget ? native.elementZoom(zoomTarget) : 1) : zoomVal);
    const at = (r, dflt) => {
      if (r === 'normal') return dflt;
      const [lo, hi] = r.rangeName === null || st.subject === null ? [start, end] : named[r.rangeName];
      const px = r.offset[1] === 'percent' ? (r.offset[0] === 0 ? lo : r.offset[0] === 100 ? hi : lo + (hi - lo) * r.offset[0] / 100)
        : r.offset[1] === 'calc' ? lo + (hi - lo) * r.offset[0] / 100 + r.offset[2] * zoom()
        : lo + r.offset[0] * zoom();
      return (px - start) / length * 100;
    };
    return [at(rs, 0), at(re, 100)];
  }

  class ScrollTimeline extends AnimationTimeline {
    constructor(options = {}) {
      const self = Reflect.construct(Object, [], new.target);
      if (options !== undefined && options !== null && !isObject(options)) {
        throw new TypeError("Failed to construct 'ScrollTimeline': The provided value is not of type 'ScrollTimelineOptions'.");
      }
      let source = scrollingElement();
      if (isObject(options)) {
        const srcOpt = options.source !== undefined ? options.source : options.scrollSource;
        if (srcOpt !== undefined) {
          if (srcOpt !== null && !isElement(srcOpt)) {
            throw new TypeError("Failed to construct 'ScrollTimeline': Failed to read the 'source' property from 'ScrollTimelineOptions': The provided value is not of type 'Element'.");
          }
          source = srcOpt;
        }
      }
      const axis = axisOf(options, 'ScrollTimeline');
      let timeRange = null;
      if (isObject(options) && options.timeRange !== undefined && options.timeRange !== 'auto') {
        timeRange = toDouble(options.timeRange, 'timeRange');
      }
      timelines.set(self, { scroll: true, source, subject: null, axis, inset: [[0, 0], [0, 0]], timeRange });
      return self;
    }
    get source() {
      const st = brand(timelines, this, 'a ScrollTimeline');
      if (st.subject !== null || st.nearest) {
        const state = stateOf(st);
        // (A CSS `scroll(nearest)` timeline without a layout yet: the viewport's.)
        return state ? (state[3] === null ? scrollingElement() : state[3]) : (st.nearest ? scrollingElement() : null);
      }
      return st.source;
    }
    get axis() { return brand(timelines, this, 'a ScrollTimeline').axis; }
    get currentTime() {
      const st = brand(timelines, this, 'a ScrollTimeline');
      if (!isScrollTimelineState(st)) return null;
      const state = stateOf(st);
      if (state === null) return null;
      const [offset, start, end] = state;
      if (!(end > start)) return null;
      return percent((offset - start) / (end - start) * 100);
    }
    get duration() {
      brand(timelines, this, 'a ScrollTimeline');
      return percent(100);
    }
  }
  class ViewTimeline extends ScrollTimeline {
    constructor(options) {
      const self = Reflect.construct(Object, [], new.target);
      if (options !== undefined && options !== null && !isObject(options)) {
        throw new TypeError("Failed to construct 'ViewTimeline': The provided value is not of type 'ViewTimelineOptions'.");
      }
      let subject = null;
      if (isObject(options) && options.subject !== undefined && options.subject !== null) {
        if (!isElement(options.subject)) {
          throw new TypeError("Failed to construct 'ViewTimeline': Failed to read the 'subject' property from 'ViewTimelineOptions': The provided value is not of type 'Element'.");
        }
        subject = options.subject;
      }
      const axis = axisOf(options, 'ViewTimeline');
      const inset = insetOf(options);
      timelines.set(self, { scroll: true, source: null, subject, axis, inset, view: true });
      return self;
    }
    get subject() { return brand(timelines, this, 'a ViewTimeline').subject; }
    get startOffset() {
      const st = brand(timelines, this, 'a ViewTimeline');
      const state = st.subject === null ? null : stateOf(st);
      return state ? pxValue(state[1]) : null;
    }
    get endOffset() {
      const st = brand(timelines, this, 'a ViewTimeline');
      const state = st.subject === null ? null : stateOf(st);
      return state ? pxValue(state[2]) : null;
    }
  }
  Object.defineProperty(ScrollTimeline.prototype, Symbol.toStringTag, { value: 'ScrollTimeline', configurable: true });
  Object.defineProperty(ViewTimeline.prototype, Symbol.toStringTag, { value: 'ViewTimeline', configurable: true });


  // ----- effects --------------------------------------------------------------

  const effects = new WeakMap();
  class AnimationEffect {
    constructor() { throw illegal(); }
    getTiming() {
      const st = brand(effects, this, 'an AnimationEffect');
      // (A CSS animation's timing follows its style: a style change since is applied first.)
      if (st.animation && st.animation.cssOwner) native.flushPlayback();
      const t = st.timing;
      const p = t.pct || {};
      return {
        delay: p.delay ? percent(t.delay) : t.delay, endDelay: p.endDelay ? percent(t.endDelay) : t.endDelay, fill: t.fill,
        iterationStart: t.iterationStart, iterations: t.iterations, duration: p.duration ? percent(t.duration) : t.duration, direction: t.direction, easing: t.easing.text,
      };
    }
    getComputedTiming() {
      const st = brand(effects, this, 'an AnimationEffect');
      if (st.animation && st.animation.cssOwner) native.flushPlayback();
      const t = timingOn(st);
      const c = computedTimingOf(st);
      const onProgress = st.animation && progressBased(st.animation);
      const time = v => (onProgress && v !== null ? percent(v) : v);
      // (The delays as specified, as Chromium reports them; the rest in percentages.)
      return {
        delay: st.timing.pct && st.timing.pct.delay ? percent(st.timing.delay) : st.timing.delay,
        endDelay: st.timing.pct && st.timing.pct.endDelay ? percent(st.timing.endDelay) : st.timing.endDelay, fill: t.fill === 'auto' ? 'none' : t.fill,
        iterationStart: t.iterationStart, iterations: t.iterations, duration: time(iterationDuration(t)),
        direction: t.direction, easing: t.easing.text, endTime: time(c.end), activeDuration: time(c.active),
        localTime: time(c.localTime), progress: c.progress, currentIteration: c.currentIteration,
        startTime: time(0),
      };
    }
    updateTiming(timing = {}) {
      const st = brand(effects, this, 'an AnimationEffect');
      const next = updateTimingFrom(st.timing, timing, false);
      // An animation on a progress-based timeline repeats within a finite range: no infinite
      // iteration count (Chromium; WPT scroll-animations `scroll-timelines/effect-updateTiming`).
      if (st.animation && progressBased(st.animation) && next.iterations === Infinity) {
        throw new TypeError("Failed to execute 'updateTiming' on 'AnimationEffect': iterations cannot be Infinity on a progress-based timeline.");
      }
      st.timing = next;
      if (st.animation) {
        st.animation.scripted = true;
        // (CSS no longer sets the timing properties script set: CSS Animations 2 § 4.2.)
        if (isObject(timing)) {
          for (const f of ['delay', 'endDelay', 'fill', 'iterationStart', 'iterations', 'duration', 'direction', 'easing']) {
            if (timing[f] !== undefined) override(st.animation, 'timing:' + f);
          }
        }
        timingChanged(st.animation);
      }
    }
    get parent() { return brand(effects, this, 'an AnimationEffect').parentGroup || null; }
    get previousSibling() {
      const st = brand(effects, this, 'an AnimationEffect');
      const p = st.parentGroup ? groupChildren.get(st.parentGroup) : null;
      if (!p) return null;
      const idx = p.indexOf(this);
      return idx > 0 ? p[idx - 1] : null;
    }
    get nextSibling() {
      const st = brand(effects, this, 'an AnimationEffect');
      const p = st.parentGroup ? groupChildren.get(st.parentGroup) : null;
      if (!p) return null;
      const idx = p.indexOf(this);
      return idx >= 0 && idx + 1 < p.length ? p[idx + 1] : null;
    }
    before(...effectsToInsert) {
      const st = brand(effects, this, 'an AnimationEffect');
      if (!st.parentGroup) return;
      insertAroundEffect(st.parentGroup, this, effectsToInsert, 0);
    }
    after(...effectsToInsert) {
      const st = brand(effects, this, 'an AnimationEffect');
      if (!st.parentGroup) return;
      insertAroundEffect(st.parentGroup, this, effectsToInsert, 1);
    }
    replace(...effectsToInsert) {
      const st = brand(effects, this, 'an AnimationEffect');
      const parent = st.parentGroup;
      if (!parent) return;
      insertAroundEffect(parent, this, effectsToInsert, 1);
      removeFromGroup(this);
    }
    remove() {
      brand(effects, this, 'an AnimationEffect');
      removeFromGroup(this);
    }
  }

  const groupChildren = new WeakMap();
  const nodeLists = new WeakMap();
  function removeFromGroup(eff) {
    const st = effects.get(eff);
    if (!st || !st.parentGroup) return;
    const list = groupChildren.get(st.parentGroup);
    if (list) {
      const i = list.indexOf(eff);
      if (i >= 0) list.splice(i, 1);
    }
    st.parentGroup = null;
  }
  function insertAroundEffect(parent, ref, items, offset) {
    const list = groupChildren.get(parent);
    if (!list) return;
    const valid = items.filter(x => {
      if (!effects.has(x)) throw new TypeError('The provided value is not of type AnimationEffect');
      return x !== parent;
    });
    let idx = list.indexOf(ref) + offset;
    for (const item of valid) {
      removeFromGroup(item);
      effects.get(item).parentGroup = parent;
      idx = list.indexOf(ref) + offset;
      list.splice(idx, 0, item);
      offset++;
    }
  }
  const { AnimationNodeList, GroupEffect, SequenceEffect } = native.groupClasses();
  const _groupImpl = {
    nodeListLength(nl) { return brand(nodeLists, nl, 'an AnimationNodeList').length; },
    nodeListItem(nl, index) {
      const list = brand(nodeLists, nl, 'an AnimationNodeList');
      const i = Number(index) >>> 0;
      return i < list.length ? list[i] : null;
    },
    initGroup(self, children, timing, ListCtor) {
      const list = [];
      const childArr = children === null || children === undefined ? [] : [...children];
      for (const c of childArr) {
        if (!effects.has(c)) throw new TypeError("Failed to construct 'GroupEffect': parameter 1 contains non-AnimationEffect.");
        removeFromGroup(c);
        effects.get(c).parentGroup = self;
        list.push(c);
      }
      groupChildren.set(self, list);
      const nl = Reflect.construct(Object, [], ListCtor);
      nodeLists.set(nl, list);
      effects.set(self, {
        keyframe: false, target: null, pseudo: null, timing: updateTimingFrom(defaultTiming(), timing, true),
        animation: null, parentGroup: null, nodeList: nl,
      });
    },
    children(self) { return brand(effects, self, 'a GroupEffect').nodeList; },
    firstChild(self) { const l = groupChildren.get(brand(effects, self, 'a GroupEffect') && self); return l && l.length ? l[0] : null; },
    lastChild(self) { const l = groupChildren.get(brand(effects, self, 'a GroupEffect') && self); return l && l.length ? l[l.length - 1] : null; },
    cloneGroup(self, GroupCtor) {
      brand(effects, self, 'a GroupEffect');
      const cloned = (groupChildren.get(self) || []).map(c => c.clone ? c.clone() : new KeyframeEffect(c));
      return new GroupCtor(cloned, self.getTiming());
    },
    cloneSeq(self, SeqCtor) {
      brand(effects, self, 'a SequenceEffect');
      const cloned = (groupChildren.get(self) || []).map(c => c.clone ? c.clone() : new KeyframeEffect(c));
      return new SeqCtor(cloned, self.getTiming());
    },
    prepend(self, items) {
      brand(effects, self, 'a GroupEffect');
      const list = groupChildren.get(self);
      const valid = items.map(x => { if (!effects.has(x)) throw new TypeError('The provided value is not of type AnimationEffect'); return x; });
      for (let i = valid.length - 1; i >= 0; i--) {
        removeFromGroup(valid[i]);
        effects.get(valid[i]).parentGroup = self;
        list.unshift(valid[i]);
      }
    },
    append(self, items) {
      brand(effects, self, 'a GroupEffect');
      const list = groupChildren.get(self);
      const valid = items.map(x => { if (!effects.has(x)) throw new TypeError('The provided value is not of type AnimationEffect'); return x; });
      for (const item of valid) {
        removeFromGroup(item);
        effects.get(item).parentGroup = self;
        list.push(item);
      }
    },
  };

  // An effect's timing on a progress-based timeline, in percentages of it: an `auto` duration
  // fills it (iterations share it); times are proportions of delay + duration x iterations +
  // end delay (Web Animations 2, "converting time values to proportions").
  function timingOn(effect) {
    const t = effect.timing;
    const anim = effect.animation;
    if (!anim || !progressBased(anim)) return t;
    // (Spread over the animation's attachment range, `rangeStart` to `rangeEnd`.)
    const range = rangeOffsets(anim) || [0, 100];
    const span = Math.max(range[1] - range[0], 0);
    const p = t.pct;
    if (p && (p.delay || p.endDelay || p.duration)) {
      // Percentages are of the attachment range; an `auto` duration is what the delays leave of it.
      const delay = p.delay ? t.delay * span / 100 : t.delay, endDelay = p.endDelay ? t.endDelay * span / 100 : t.endDelay;
      let duration = t.duration;
      if (duration === 'auto') duration = t.iterations > 0 && t.iterations !== Infinity ? Math.max(span - delay - endDelay, 0) / t.iterations : 0;
      else if (p.duration) duration = duration * span / 100;
      return { ...t, delay, endDelay, duration };
    }
    // (An infinite duration fills the range as `auto` does: Chrome, WPT scroll-animations
    // `scroll-timelines/effect-updateTiming`.)
    if (t.duration === 'auto' || t.duration === Infinity) {
      return { ...t, delay: 0, endDelay: 0, duration: t.iterations > 0 && t.iterations !== Infinity ? span / t.iterations : 0 };
    }
    const total = t.delay + t.duration * t.iterations + t.endDelay;
    if (!(total > 0) || total === Infinity) return { ...t, delay: 0, endDelay: 0, duration: 0 };
    const k = span / total;
    return { ...t, delay: t.delay * k, endDelay: t.endDelay * k, duration: t.duration * k };
  }

  function computedTimingOf(effect) {
    const anim = effect.animation;
    const localTime = anim
      ? (anim.isWorklet ? (anim.workletLocalTimes[anim.workletEffects.indexOf(effect)] ?? null) : currentTimeOf(anim))
      : null;
    const rate = anim ? anim.rate : 1;
    let bounds = null;
    if (anim && progressBased(anim)) {
      const st = timelines.get(anim.timeline);
      const state = stateOf(st);
      if (state) {
        const t = timingOn(effect);
        const activeAfter = Math.max(Math.min(t.delay + activeDuration(t), endTime(t)), 0);
        const tt = timelineTime(anim.timeline);
        const unclamped = tt !== null && anim.startTime !== null ? (tt - anim.startTime) * rate : localTime;
        const atStart = state[0] <= 0 || (rate === -1 && state[0] >= state[7]);
        const atEnd = state[0] >= state[7] && (unclamped === null || unclamped <= activeAfter + 1e-5);
        bounds = [atStart, atEnd];
      }
    }
    const c = computeTiming(timingOn(effect), localTime, rate, bounds);
    c.localTime = localTime;
    return c;
  }

  function keyframeMember(property) {
    if (property.startsWith('--')) return property;
    if (property === 'offset') return 'cssOffset';
    if (property === 'float') return 'cssFloat';
    return property.replace(/-([a-z])/g, (_, c) => c.toUpperCase());
  }

  function exposedFrames(st) {
    if (!st.cssFrameSource) return st.cssFrames ?? st.frames;
    const { target, name, easing, pseudo } = st.cssFrameSource;
    const steps = native.animationFrames(target, name, pseudo);
    if (!steps) return st.cssFrames ?? [];
    const frames = [];
    // The keyframes at timeline range offsets (`entry 25%`), in the order the rule gives them, with
    // where this effect's timeline puts them now (null: nowhere, as for a document timeline).
    const ranged = [];
    const underlying = new Map();
    for (const [offset, timing, composition, properties, range] of steps) {
      const frameEasing = timing ?? easing, composite = composition ?? 'auto';
      let frame, entry = null;
      if (range) {
        const [rangeName, pct] = range;
        // (Keyframes of one range position, easing and composite are one: the later declarations
        // win, in the later one's place.)
        const same = ranged.findIndex(r => r.rangeName === rangeName && r.pct === pct && r.frame.easing === frameEasing && r.frame.composite === composite);
        entry = same < 0 ? { rangeName, pct, frame: { offset: `${rangeName} ${pct}%`, easing: frameEasing, composite }, at: rangeFrameOffset(st, rangeName, pct), reach: null } : ranged.splice(same, 1)[0];
        // Where the keyframe stands for the neutral ones: its offset if the timeline places it; on a
        // progress timeline that cannot (inactive, a zero-length range) its percentage, as Chromium
        // does; on a document timeline nowhere (its properties are not the effect's).
        entry.reach = entry.at !== null && !Number.isNaN(entry.at) ? entry.at : (st.animation && progressBased(st.animation) ? pct / 100 : null);
        ranged.push(entry);
        frame = entry.frame;
      } else {
        frame = frames.find(f => f.offset === offset && f.easing === frameEasing && f.composite === composite);
        if (!frame) {
          frame = { offset, easing: frameEasing, composite };
          frames.push(frame);
        }
      }
      // (A keyframe the timeline places nowhere has no say in which properties are animated.)
      const counts = !entry || entry.reach !== null;
      for (const [property, value, base] of properties) {
        const member = keyframeMember(property);
        frame[member] = value;
        if (counts) underlying.set(member, base);
      }
    }
    if (!underlying.size && !ranged.length) return st.cssFrames = [];
    // A property no keyframe at or beyond the start (the end) gives gets a neutral keyframe there:
    // one at a negative (past-1) range offset covers it, as in Chromium.
    const placed = ranged.filter(r => r.reach !== null);
    for (const offset of [0, 1]) {
      const reaches = at => (offset === 0 ? at <= 0 : at >= 1);
      const missing = [...underlying].filter(([key]) => !frames.some(f => reaches(f.offset) && Object.hasOwn(f, key)) &&
        !placed.some(r => reaches(r.reach) && Object.hasOwn(r.frame, key)));
      if (missing.length) {
        const endpoint = frames.find(f => f.offset === offset && f.easing === easing &&
          (f.composite === 'auto' || f.composite === 'replace'));
        if (endpoint) Object.assign(endpoint, Object.fromEntries(missing));
        else {
          const neutral = { offset, easing, composite: 'replace', ...Object.fromEntries(missing) };
          const index = frames.findIndex(f => f.offset > offset);
          frames.splice(index < 0 ? frames.length : index, 0, neutral);
        }
      }
    }
    // The range keyframes follow the others: in the rule's order, or, with each placed on the
    // timeline, in the order of their offsets.
    if (ranged.every(r => r.at !== null && !Number.isNaN(r.at))) ranged.sort((a, b) => a.at - b.at);
    frames.push(...ranged.map(r => r.frame));
    return st.cssFrames = processKeyframes(frames);
  }

  class KeyframeEffect extends AnimationEffect {
    constructor(target, keyframes = null, options = undefined) {
      const self = Reflect.construct(Object, [], new.target);
      let st;
      if (arguments.length === 1 && effects.has(target) && effects.get(target).keyframe) {
        const src = effects.get(target);
        st = {
          keyframe: true, target: src.target, pseudo: src.pseudo, frames: exposedFrames(src), composite: src.composite,
          iterationComposite: src.iterationComposite, timing: { ...src.timing }, animation: null,
        };
      } else {
        if (target !== null && !isElement(target)) {
          throw new TypeError("Failed to construct 'KeyframeEffect': parameter 1 is not of type 'Element'.");
        }
        st = {
          keyframe: true, target, pseudo: null, frames: [], composite: 'replace', iterationComposite: 'replace',
          timing: defaultTiming(), animation: null,
        };
        st.timing = updateTimingFrom(st.timing, options, true);
        if (isObject(options)) {
          if (options.composite !== undefined) {
            const c = String(options.composite);
            if (!COMPOSITES.includes(c)) throw new TypeError(`'${c}' is not a valid value for composite`);
            st.composite = c;
          }
          // (Dictionary members in lexicographic order: composite, iterationComposite, pseudoElement.)
          if (options.iterationComposite !== undefined) {
            const c = String(options.iterationComposite);
            if (!ITERATION_COMPOSITES.includes(c)) throw new TypeError(`'${c}' is not a valid value for iterationComposite`);
            st.iterationComposite = c;
          }
          if (options.pseudoElement !== undefined && options.pseudoElement !== null) {
            st.pseudo = pseudoElement(options.pseudoElement);
          }
        }
        st.frames = processKeyframes(keyframes);
      }
      st.object = self;
      effects.set(self, st);
      return self;
    }
    get target() { return brand(effects, this, 'a KeyframeEffect').target; }
    set target(value) {
      const st = brand(effects, this, 'a KeyframeEffect');
      if (value !== null && !isElement(value)) throw new TypeError("The provided value is not of type 'Element'.");
      st.target = value;
      effectChanged(st);
    }
    get pseudoElement() { return brand(effects, this, 'a KeyframeEffect').pseudo; }
    set pseudoElement(value) {
      const st = brand(effects, this, 'a KeyframeEffect');
      st.pseudo = value === null ? null : pseudoElement(value);
      effectChanged(st);
    }
    get composite() { return brand(effects, this, 'a KeyframeEffect').composite; }
    set composite(value) {
      const st = brand(effects, this, 'a KeyframeEffect');
      const c = String(value);
      if (COMPOSITES.includes(c)) st.composite = c;
      if (st.animation) override(st.animation, 'composite');
      effectChanged(st);
    }
    get iterationComposite() { return brand(effects, this, 'a KeyframeEffect').iterationComposite; }
    set iterationComposite(value) {
      const st = brand(effects, this, 'a KeyframeEffect');
      const c = String(value);
      if (ITERATION_COMPOSITES.includes(c)) st.iterationComposite = c;
      effectChanged(st);
    }
    getKeyframes() {
      const st = brand(effects, this, 'a KeyframeEffect');
      if (st.animation && st.animation.cssOwner) native.flushPlayback();
      return exposedFrames(st).map(f => {
        const out = {
          offset: isRangeOffset(f.offset) ? { rangeName: f.offset.rangeName, offset: percent(f.offset.pct) } : f.offset,
          computedOffset: frameOffset(st, f), easing: f.easing.text, composite: f.composite,
        };
        for (const [key, { prop, value }] of f.values) {
          if (st.cssFrames) out[key] = value;
          else {
            const serialized = native.keyframeValue(prop, value);
            if (serialized !== null) out[key] = serialized;
          }
        }
        return out;
      });
    }
    setKeyframes(keyframes) {
      const st = brand(effects, this, 'a KeyframeEffect');
      if (arguments.length < 1) {
        throw new TypeError("Failed to execute 'setKeyframes' on 'KeyframeEffect': 1 argument required, but only 0 present.");
      }
      st.frames = processKeyframes(keyframes);
      st.cssFrames = null;
      st.cssFrameSource = null;
      effectChanged(st);
    }
  }
  // The effect's animation draws something else now.
  function effectChanged(st) {
    if (!st.animation) return;
    st.animation.scripted = true;
    report(st.animation);
    scheduleReplacementCheck(st.animation);
  }
  function pseudoElement(value) {
    const s = String(value);
    if (/^::view-transition(?:$|-)/i.test(s)) {
      const normalized = native.validViewPseudo(s);
      if (normalized !== null) return normalized;
    }
    if (/^:(before|after|first-line|first-letter)$/i.test(s)) {
      return '::' + s.slice(1).toLowerCase();
    }
    if (/^::(before|after|marker|first-line|first-letter|placeholder|selection|backdrop)$/i.test(s)) {
      return s.toLowerCase();
    }
    if (/^::(part|highlight)\([a-zA-Z0-9_-]+\)$/i.test(s)) {
      const idx = s.indexOf('(');
      return s.slice(0, idx).toLowerCase() + s.slice(idx);
    }
    if (/^::(checkmark|picker-icon|picker\([a-z-]+\))$/i.test(s)) {
      return s.toLowerCase();
    }
    throw new DOMEx(`'${s}' is not a valid pseudo-element.`, 'SyntaxError');
  }
  for (const [cls, name] of [[AnimationEffect, 'AnimationEffect'], [KeyframeEffect, 'KeyframeEffect']]) {
    Object.defineProperty(cls.prototype, Symbol.toStringTag, { value: name, configurable: true });
  }

  // ----- events -------------------------------------------------------------

  const eventTimes = new WeakMap();
  class AnimationPlaybackEvent extends Ev {
    constructor(type, init = {}) {
      if (arguments.length < 1) {
        throw new TypeError("Failed to construct 'AnimationPlaybackEvent': 1 argument required, but only 0 present.");
      }
      super(type, init);
      const tag = new.target && new.target.prototype && new.target.prototype[Symbol.toStringTag];
      if (tag) Object.defineProperty(this, Symbol.toStringTag, { value: tag, configurable: true });
      const nullable = v => (v === undefined || v === null ? null : (typeof CSSUnitValue === 'function' && v instanceof CSSUnitValue ? v : Number(v)));
      eventTimes.set(this, {
        currentTime: isObject(init) ? nullable(init.currentTime) : null,
        timelineTime: isObject(init) ? nullable(init.timelineTime) : null,
      });
    }
    get currentTime() { return brand(eventTimes, this, 'an AnimationPlaybackEvent').currentTime; }
    get timelineTime() { return brand(eventTimes, this, 'an AnimationPlaybackEvent').timelineTime; }
  }
  Object.defineProperty(AnimationPlaybackEvent.prototype, Symbol.toStringTag, { value: 'AnimationPlaybackEvent', configurable: true });

  // ----- animations -----------------------------------------------------------

  const animations = new WeakMap();
  // Every animation that may be relevant (not idle), in composite order.
  const live = new Set();
  let sequence = 0;

  function deferred() {
    let resolve, reject;
    const promise = new P((y, n) => { resolve = y; reject = n; });
    return { promise, resolve, reject, settled: false };
  }
  function settle(d, value, rejected) {
    if (d.settled) return;
    d.settled = true;
    if (rejected) {
      apply(promiseThen, d.promise, [undefined, () => {}]);
      d.reject(value);
    } else {
      d.resolve(value);
    }
  }

  function currentTimeOf(a) {
    if (a.holdTime !== null) return a.holdTime + 0;
    const t = timelineTime(a.timeline);
    if (t === null || a.startTime === null) return null;
    return (t - a.startTime) * a.rate + 0;
  }
  const effectiveRate = a => (a.pendingRate !== null ? a.pendingRate : a.rate);
  const endOf = a => (a.isWorklet ? Infinity : a.effect ? endTime(timingOn(a.effect)) : 0);
  function applyPendingRate(a) {
    if (a.pendingRate === null) return;
    a.rate = a.pendingRate;
    a.pendingRate = null;
  }

  function playStateOf(a) {
    const ct = currentTimeOf(a);
    if (ct === null && a.startTime === null && a.pending === null) return 'idle';
    if (a.pending === 'pause' || (a.startTime === null && a.pending !== 'play')) return 'paused';
    if (ct !== null && ((effectiveRate(a) > 0 && ct >= endOf(a)) || (effectiveRate(a) < 0 && ct <= 0))) return 'finished';
    return 'running';
  }

  function silentlySetCurrentTime(a, seek) {
    if (seek === null) {
      if (currentTimeOf(a) !== null) throw new TypeError('The current time cannot be set to null');
      return;
    }
    const tt = timelineTime(a.timeline);
    if (a.holdTime !== null || a.startTime === null || tt === null || a.rate === 0) a.holdTime = seek;
    else a.startTime = tt - seek / a.rate;
    if (tt === null) a.startTime = null;
    a.previousTime = null;
  }

  function cancelPending(a) {
    a.pending = null;
    a.pauseAligned = false;
    a.pendingGen++;
  }

  function schedulePending(a, kind, generationTime) {
    a.pending = kind;
    const gen = ++a.pendingGen;
    let tries = 0;
    const attempt = () => {
      if (a.pendingGen !== gen || a.pending !== kind) return;
      // A CSS run's pending task first takes the engine's state: a style change event may have
      // canceled it (a transition then goes idle with `ready` rejected, not resolved here).
      if (a.cssOwner) {
        native.flushPlayback();
        if (a.pendingGen !== gen || a.pending !== kind) return;
      }
      // (On a progress-based timeline the task runs at the frame: the timeline takes its scroll
      // position first.)
      if (progressBased(a)) pushScroll();
      // The timeline must be active for the task to run. A progress-based one may become active
      // later (laid out, shown, made scrollable): tried again at the next frames for a while, and
      // at every scroll (`progressChanged`).
      if (timelineTime(a.timeline) === null) {
        if (progressBased(a) && tries++ < 120) {
          watchProgress(a);
          schedule(16, attempt);
        }
        return;
      }
      if (a.effect && a.effect.target && !native.hasBrowsingContext(a.effect.target)) {
        return;
      }
      if (kind === 'play') runPendingPlay(a, generationTime); else runPendingPause(a);
    };
    // A progress-based timeline's pending task runs after the next frame, as the timeline moves.
    // (At the start of that frame, before its callbacks that script requested later, as the
    // frame's "update animations" step.)
    if (progressBased(a) && requestFrame !== null) apply(requestFrame, globalThis, [attempt]);
    else if (pendingBatch !== null && pendingBatch.at === scheduled) pendingBatch.run.push(attempt);
    else {
      // Pending play and pause tasks of animations made together run together, in one task that
      // reads the timeline once: they start at one time, as the animations made in one frame do
      // when the next "update animations and send events" runs their tasks (Web Animations 1,
      // "play an animation": "schedule a task to run as soon as the animation is ready").
      const run = [attempt];
      schedule(0, () => {
        if (pendingBatch !== null && pendingBatch.run === run) pendingBatch = null;
        // (One that throws does not keep the others from running, as separate tasks would not.)
        let failure = null;
        for (const task of run) {
          try { task(); } catch (e) { if (failure === null) failure = { e }; }
        }
        if (failure !== null) throw failure.e;
      });
      pendingBatch = { run, at: scheduled };
    }
  }
  let pendingBatch = null;

  // Animations on progress-based timelines whose state may change as the page scrolls (their
  // finished state, a pending task waiting for an active timeline): looked at again after each
  // scroll, as a browser does at the frame after it.
  const progressWatched = new Set();
  let progressListening = false;
  let progressQueued = false;
  function watchProgress(a) {
    const fresh = !progressWatched.has(a);
    progressWatched.add(a);
    // A scroll-driven CSS animation's first phase is known at the frame after it started (its
    // events follow its phases).
    if (fresh && a.css === CSS_ANIMATION) queueProgressPass();
    if (progressListening) return;
    progressListening = true;
    apply(addListener, globalThis, ['scroll', progressChanged, { capture: true, passive: true }]);
  }
  function progressChanged() {
    // At the scroll event, which the frame dispatches before its animation frame callbacks: the
    // timelines take the scroll position then and the animations on them update with it
    // ("update animations and send events"; a frame callback sees a finished animation running
    // again after scrolling back, WPT scroll-animations `scroll-timelines/scroll-animation`).
    progressPass();
    // And again after the next frame: a view timeline's ranges and a scroll timeline's offset
    // are laid out by then, so an animation that reached its end or left it only now (WPT
    // scroll-animations `view-timelines/animation-events`, `scroll-timelines/
    // play-state-unresolved-timeline`) finishes, and its events fire, then.
    queueProgressPass();
  }
  function queueProgressPass() {
    if (progressQueued) return;
    progressQueued = true;
    const later = fn => (requestFrame !== null ? apply(requestFrame, globalThis, [() => schedule(0, fn)]) : schedule(16, fn));
    later(() => {
      progressQueued = false;
      progressPass();
    });
  }
  // pyro: the animation events of a scroll-driven CSS animation follow its phases as the page
  // scrolls (CSS Animations 2 "animation events"): `animationstart` going from before or after
  // (or idle: not looked at yet) to active, `animationend` going from active to before or after,
  // both going across the active phase, `animationiteration` at a new iteration while active. The
  // engine has no time to plan them by (`animation_events.rs` `fire_driven_event`).
  function sendCssEvents(a) {
    if (a.css !== CSS_ANIMATION || !a.scrollDriven || a.cssId == null || !a.effect || playStateOf(a) === 'idle') return;
    const timing = computedTimingOf(a.effect);
    const phase = timing.phase;
    // (An inactive timeline: no phase to compare.)
    if (phase === 'none') return;
    const was = a.eventPhase === undefined ? 'idle' : a.eventPhase;
    const iteration = timing.currentIteration;
    a.eventPhase = phase;
    const sent = [];
    if (was !== phase) {
      const start = phase === 'active' ? was !== 'active' : (was === 'idle' ? phase === 'after' : was === 'before' || was === 'after');
      if (start && !(was === 'active')) sent.push('animationstart');
      if (phase !== 'active' && (was === 'active' || start)) sent.push('animationend');
    } else if (phase === 'active' && a.eventIteration !== undefined && iteration !== a.eventIteration) {
      sent.push('animationiteration');
    }
    a.eventIteration = phase === 'active' ? iteration : undefined;
    for (const type of sent) native.fireCssEvent(a.cssId, type);
  }
  function progressPass() {
    pushScroll();
    for (const a of [...progressWatched]) {
      if (a.pending !== null) {
        if (timelineTime(a.timeline) !== null) {
          if (a.pending === 'play') runPendingPlay(a); else runPendingPause(a);
          sendCssEvents(a);
        }
        continue;
      }
      // (Its finished state first: one that left its range finishes now.) An idle one stops
      // being watched; a finished one stays (scrolling back plays it again).
      updateFinished(a, false, false);
      sendCssEvents(a);
      if (playStateOf(a) === 'idle' || !a.effect) progressWatched.delete(a);
    }
  }

  function runPendingPlay(a, ready = timelineTime(a.timeline)) {
    // On a progress-based timeline the start time aligns with its start (or end, playing
    // backwards): the animation's progress is the timeline's (Web Animations 2, auto-aligned
    // start time), unless script seeked it.
    if (progressBased(a) && a.autoAlign) {
      applyPendingRate(a);
      const range = rangeOffsets(a) || [0, 100];
      a.startTime = a.rate >= 0 ? range[0] : range[1];
      a.holdTime = null;
      a.autoAlign = false;
      // (Its start time stays the range's until script sets one: a new range moves it, `rangeChanged`.)
      a.alignedStart = a.startTime;
      a.pending = null;
      settle(a.ready, a.self, false);
      // (The aligned start time places it as a seek would: past its end it holds the time the
      // timeline gives, not the one it had; Chromium, WPT scroll-animations
      // `view-timelines/range-boundary`.)
      updateFinished(a, true, false);
      return;
    }
    if (a.holdTime !== null) {
      applyPendingRate(a);
      a.startTime = a.rate === 0 ? ready : ready - a.holdTime / a.rate;
      if (a.rate !== 0) a.holdTime = null;
    } else if (a.startTime !== null && a.pendingRate !== null) {
      const match = (ready - a.startTime) * a.rate;
      applyPendingRate(a);
      if (a.rate === 0) a.holdTime = match;
      else a.startTime = ready - match / a.rate;
    }
    a.pending = null;
    settle(a.ready, a.self, false);
    updateFinished(a, false, false);
  }

  function runPendingPause(a) {
    const ready = timelineTime(a.timeline);
    if (a.startTime !== null && a.holdTime === null) a.holdTime = (ready - a.startTime) * a.rate;
    else if (a.startTime === null && a.holdTime === null && a.pauseAligned && progressBased(a)) {
      const range = rangeOffsets(a) || [0, 100];
      a.holdTime = (ready - (a.rate >= 0 ? range[0] : range[1])) * a.rate;
    }
    a.pauseAligned = false;
    applyPendingRate(a);
    a.startTime = null;
    a.pending = null;
    settle(a.ready, a.self, false);
    updateFinished(a, false, false);
  }

  function play(a, autoRewind) {
    if (a.isWorklet && (!a.workletEffects || a.workletEffects.length === 0 || a.workletEffects.some(e => !e.frames || e.frames.length === 0))) {
      throw invalidState('Cannot play WorkletAnimation without keyframes.');
    }
    const abortedPause = a.pending === 'pause';
    let hasPendingReady = false;
    let seek = null;
    const rate = effectiveRate(a);
    const ct = currentTimeOf(a);
    const end = endOf(a);
    // (A progress-based timeline's play always aligns the start time with the timeline.)
    const wasAutoAlign = a.autoAlign;
    if (progressBased(a) && autoRewind) a.autoAlign = true;
    const realign = progressBased(a) && a.autoAlign && !wasAutoAlign && a.startTime !== null;
    if (autoRewind && rate >= 0 && (ct === null || ct < 0 || ct >= end)) seek = 0;
    else if (autoRewind && rate < 0 && (ct === null || ct <= 0 || ct > end)) {
      if (end === Infinity) throw invalidState('Cannot play reversed Animation with infinite target effect end.');
      seek = end;
    } else if (rate === 0 && ct === null) seek = 0;
    // (An auto-aligned start time leaves the start and hold times unresolved until the pending
    // play aligns it with an active timeline: on an inactive one the animation shows nothing,
    // Web Animations 2 "play an animation"; WPT scroll-animations view-timelines/
    // view-timeline-on-display-none-element.)
    const aligning = progressBased(a) && a.autoAlign && seek !== null;
    if (seek !== null) a.holdTime = aligning ? null : seek;
    if (a.holdTime !== null || aligning || realign) a.startTime = null;
    if (a.pending !== null) {
      cancelPending(a);
      hasPendingReady = true;
    }
    if (a.holdTime === null && seek === null && !abortedPause && a.pendingRate === null && !realign) return;
    if (!hasPendingReady) a.ready = deferred();
    if (a.isWorklet) workletAnimations.add(a);
    schedulePending(a, 'play');
    track(a);
    updateFinished(a, false, false);
  }

  function pause(a) {
    if (a.pending === 'pause') return;
    if (playStateOf(a) === 'paused') return;
    let seek = null;
    let align = false;
    if (currentTimeOf(a) === null) {
      if (progressBased(a)) {
        // On a progress-based timeline an idle animation has no time yet: the pending pause
        // gives it the timeline's current time (or waits until active; Web Animations 2).
        align = true;
      } else if (a.rate >= 0) seek = 0;
      else {
        if (endOf(a) === Infinity) throw invalidState('Cannot pause reversed Animation with infinite target effect end.');
        seek = endOf(a);
      }
    }
    if (seek !== null) a.holdTime = seek;
    let hasPendingReady = false;
    if (a.pending === 'play') {
      cancelPending(a);
      hasPendingReady = true;
    }
    if (!hasPendingReady) a.ready = deferred();
    if (a.isWorklet) workletAnimations.add(a);
    schedulePending(a, 'pause');
    a.pauseAligned = align;
    track(a);
    updateFinished(a, false, false);
  }

  function updateFinished(a, didSeek, sync) {
    let unconstrained;
    if (didSeek) unconstrained = currentTimeOf(a);
    else {
      const t = timelineTime(a.timeline);
      unconstrained = t === null || a.startTime === null ? null : (t - a.startTime) * a.rate;
    }
    if (unconstrained !== null && a.startTime !== null && a.pending === null) {
      const end = endOf(a);
      if (a.rate > 0 && unconstrained >= end) {
        a.holdTime = didSeek ? unconstrained : (a.previousTime === null ? end : Math.max(a.previousTime, end));
      } else if (a.rate < 0 && unconstrained <= 0) {
        a.holdTime = (didSeek ? unconstrained : (a.previousTime === null ? 0 : Math.min(a.previousTime, 0))) + 0;
      } else if (a.rate !== 0 && timelineTime(a.timeline) !== null) {
        if (didSeek && a.holdTime !== null) a.startTime = timelineTime(a.timeline) - a.holdTime / a.rate;
        a.holdTime = null;
      }
    }
    a.previousTime = currentTimeOf(a);
    const finished = playStateOf(a) === 'finished';
    const lockedCss = finished && !a.finished.settled && !didSeek && Boolean(a.cssOwner && a.effect && a.effect.target && native.inSkippedContents(a.effect.target));
    if (lockedCss) {
      const wasEmpty = lockedFinish.size === 0;
      lockedFinish.add(a);
      if (wasEmpty) {
        schedule(16, flushLockedFinish);
      }
    } else if (finished && !a.finished.settled) {
      if (sync) {
        a.finishGen++;
        finishNotification(a, didSeek);
      } else if (!a.finishQueued) {
        a.finishQueued = true;
        const gen = ++a.finishGen;
        microtask(() => {
          a.finishQueued = false;
          if (a.finishGen === gen) finishNotification(a, didSeek);
        });
      }
    }
    if (!finished && a.finished.settled) a.finished = deferred();
    if (progressBased(a) && playStateOf(a) !== 'idle') watchProgress(a);
    // Only animations getAnimations() may list stay referenced from here.
    if (isRelevant(a)) live.add(a.self); else live.delete(a.self);
    plan(a);
    report(a);
  }

  // Hands the engine the animation's state (animation_frame.rs), which
  // samples its keyframes into the cascade; `null` once it has no effect and
  // none to come without script.
  function report(a) {
    if (a.viewRun) return;
    if (a.isWorklet) {
      const state = playStateOf(a);
      const active = a.replaceState !== 'removed' && state !== 'idle';
      const effs = a.workletEffects;
      for (let i = 0; i < effs.length; i++) {
        const e = effs[i];
        if (e.workletKey === undefined) e.workletKey = reportKey();
        const lt = active ? a.workletLocalTimes[i] : null;
        const pseudo = e.pseudo === null ? 0
          : ({ '::marker': 1, '::before': 2, ':before': 2, '::after': 3, ':after': 3, '::backdrop': 4, '::checkmark': 5, '::picker-icon': 6, '::picker(select)': 7, '::first-letter': 8, ':first-letter': 8, '::first-line': 9, ':first-line': 9 })[e.pseudo] || -1;
        const target = e.keyframe && pseudo >= 0 ? e.target : null;
        if (!target || lt === null || lt === undefined || !Number.isFinite(lt)) {
          reportState(e.workletKey, null, e.target);
          continue;
        }
        const t = e.timing;
        const frames = sampledFrames(e).map(({ frame: f, offset }) => {
          const text = keyframeDeclarationText(f.values);
          return [offset, f.easing.text === 'linear' ? null : f.easing.text, f.composite === 'auto' ? null : f.composite, text];
        });
        reportState(e.workletKey, [
          target, -1, frames, null, lt, 0, null,
          t.delay, t.endDelay, t.fill === 'auto' ? 'none' : t.fill, t.iterationStart, t.iterations,
          iterationDuration(t), t.direction, t.easing.text === 'linear' ? null : t.easing.text, e.composite,
          0, pseudo, null, 0, e.iterationComposite === 'accumulate' ? 1 : 0,
        ]);
      }
      return;
    }
    // (A scroll-driven CSS animation `animation-play-state` holds is reported too: the engine would
    // follow the scroll position.)
    if (a.css !== undefined && !a.scripted && !a.cssHeld && !a.cssTimelineConverted) return;
    const e = a.effect;
    if (a.key === undefined) {
      if (!e && a.css === undefined) return;
      a.key = reportKey();
    }
    // A CSS animation's or transition's object whose effect script removed shows nothing: its
    // CSS run gives no values (the engine's `Scripted.gone`).
    if (!e) {
      const tst0 = timelineStateOf(a.timeline);
      reportState(a.key, [
        null, a.cssId, [], a.startTime, a.holdTime, a.rate, tst0 && !tst0.scroll ? tst0.origin : null,
        0, 0, 'none', 0, 1, 0, 'normal', null, 'replace', 1, 0,
      ]);
      return;
    }
    // (An effect on a list item's `::marker`, or on an element's `::before`/`::after`, is
    // reported with the element and the pseudo-element (1, 2, 3): the engine samples it into the
    // pseudo-element's style. Other pseudo-elements' effects show nothing.)
    const pseudo = !e || e.pseudo === null ? 0
      : ({ '::marker': 1, '::before': 2, ':before': 2, '::after': 3, ':after': 3, '::backdrop': 4, '::checkmark': 5, '::picker-icon': 6, '::picker(select)': 7, '::first-letter': 8, ':first-letter': 8, '::first-line': 9, ':first-line': 9 })[e.pseudo] || -1;
    const target = e && e.keyframe && pseudo >= 0 ? e.target : null;
    const timing = e && computedTimingOf(e);
    const inEffect = timing && timing.activeTime !== null;
    const coming = a.pending !== null || playStateOf(a) === 'running';
    const gone = !target || a.replaceState === 'removed' || (!inEffect && !coming) ||
      (a.timeline === null && a.holdTime === null);
    // A script animation that shows nothing leaves; a CSS animation's or
    // transition's object stays, so that its CSS run shows nothing either
    // (canceled, finished without fill, sought out of its interval).
    if (gone && a.css === undefined) {
      reportState(a.key, null);
      return;
    }
    if (!e) return;
    // (On a progress-based timeline: the timing in percentages, and the timeline the engine
    // reads the scroll position of.)
    const t = timingOn(e);
    const tst = timelineStateOf(a.timeline);
    const scrollRef = tst && tst.scroll && tst.inset
      ? [tst.subject === null ? tst.source : null, tst.subject, AXES.indexOf(tst.axis) + (tst.nearest ? 4 : 0), tst.inset[0][0], tst.inset[0][1], tst.inset[1][0], tst.inset[1][1], tst.subject === null && tst.source === null ? 1 : 0, tst.subjectPseudo || 0]
      : null;
    // A CSS animation's or transition's own effect has no keyframes (the
    // engine's are the CSS ones); one script gave it has.
    const frames = sampledFrames(e).map(({ frame: f, offset }) => {
      const text = keyframeDeclarationText(f.values);
      return [offset, f.easing.text === 'linear' ? null : f.easing.text, f.composite === 'auto' ? null : f.composite, text];
    });
    const origin = tst && !tst.scroll ? tst.origin : null;
    reportState(a.key, [
      target, a.css !== undefined ? a.cssId : -1, frames, a.startTime, a.holdTime, a.rate, origin,
      t.delay, t.endDelay, t.fill === 'auto' ? 'none' : t.fill, t.iterationStart, t.iterations,
      iterationDuration(t), t.direction, t.easing.text === 'linear' ? null : t.easing.text, e.composite,
      gone ? 1 : 0, pseudo, scrollRef,
      // A CSS run's object whose keyframes script replaced (even with none).
      a.css !== undefined && e.cssFrames == null && !e.cssFrameSource ? 1 : 0,
      // (Only a keyframe effect has an iteration composite operation; a CSS run's own keeps `replace`.)
      e.iterationComposite === 'accumulate' ? 1 : 0,
    ]);
  }

  function finishNotification(a, seeked) {
    if (playStateOf(a) !== 'finished') return;
    settle(a.finished, a.self, false);
    const ct = currentTimeOf(a);
    const scheduled = !seeked && !progressBased(a) && a.startTime !== null && a.rate !== 0 && ct !== null
      ? a.startTime + ct / a.rate
      : undefined;
    queueEvent(a, 'finish', ct, undefined, stepEvents, scheduled);
    // (A finish the timeline's ticking reached replaces right here; one a seek or a timing change
    // caused waits for the next "update animations and send events".)
    if (seeked) replaceAtNextFrame(a); else removeReplaced(a);
  }

  const replaceTriggers = new Set();
  function scheduleReplacementCheck(a) {
    if (!a) return;
    for (const anim of live) {
      const st = animations.get(anim);
      if (st && st.effect && playStateOf(st) === 'finished') replaceAtNextFrame(st);
    }
    if (a.effect && playStateOf(a) === 'finished') replaceAtNextFrame(a);
  }
  function replaceAtNextFrame(a) {
    if (!a.effect) return;
    if (replaceTriggers.size === 0 && !native.requestRenderingUpdate()) {
      schedule(0, () => {
        const list = [...replaceTriggers];
        replaceTriggers.clear();
        for (const t of list) if (t.effect) removeReplaced(t);
      });
    }
    replaceTriggers.add(a);
  }

  // Events are dispatched as tasks of their own, after the promise
  // reactions of the step that queued them (or in a trailing microtask
  // during HTML "update the rendering" Step 11).
  let stepEvents = null;
  let stepRemoves = null;
  const pendingFrameEvents = [];
  function queueEvent(a, type, currentTime, time = timelineTime(a.timeline), targetQueue = stepEvents, scheduled = undefined) {
    let tt = time;
    // (On a progress-based timeline the times are percentages: CSSNumberish.)
    if (progressBased(a)) {
      if (currentTime !== null) currentTime = percent(currentTime);
      if (tt !== null) tt = percent(tt);
    }
    const event = new AnimationPlaybackEvent(type, { currentTime, timelineTime: tt });
    const sortTime = scheduled ?? tt ?? Infinity;
    if (targetQueue !== null) {
      targetQueue.push([a, event, sortTime]);
    } else if (type === 'cancel' && native.requestRenderingUpdate()) {
      pendingFrameEvents.push([a, event, sortTime]);
    } else {
      schedule(0, () => { apply(dispatch, a.self, [event]); });
    }
  }

  const dueFinished = new Set();
  const lockedFinish = new Set();
  function flushLockedFinish() {
    if (lockedFinish.size === 0) return;
    const list = Array.from(lockedFinish);
    lockedFinish.clear();
    for (let i = 0; i < list.length; i++) {
      const a = list[i];
      if (!a.finished.settled && playStateOf(a) === 'finished') {
        updateFinished(a, false, true);
      }
    }
  }
  function collectReplacementCandidates() {
    if (live.size < 2) return;
    const byTarget = new Map();
    for (const o of live) {
      const a = animations.get(o);
      if (!a || !a.effect || !a.effect.target || playStateOf(a) !== 'finished') continue;
      if (computedTimingOf(a.effect).activeTime === null) continue;
      if (a.replaceState !== 'active' && a.replaceState !== 'persisted' && !a.cssOwner) continue;
      let byPseudo = byTarget.get(a.effect.target);
      if (!byPseudo) { byPseudo = new Map(); byTarget.set(a.effect.target, byPseudo); }
      const pseudo = a.effect.pseudo ?? null;
      let entry = byPseudo.get(pseudo);
      if (!entry) { entry = { count: 0, active: false, rep: a }; byPseudo.set(pseudo, entry); }
      entry.count++;
      if (!a.cssOwner && a.replaceState === 'active') entry.active = true;
    }
    for (const byPseudo of byTarget.values()) {
      for (const entry of byPseudo.values()) {
        if (entry.count >= 2 && entry.active) replaceTriggers.add(entry.rep);
      }
    }
  }
  function flushDueFinished() {
    const hasDue = dueFinished.size > 0 || lockedFinish.size > 0;
    const hasPendingEvents = pendingFrameEvents.length > 0;
    const prevStep = stepEvents;
    const prevRemoves = stepRemoves;
    stepEvents = [];
    stepRemoves = [];
    if (hasPendingEvents) {
      const queued = pendingFrameEvents.splice(0, pendingFrameEvents.length);
      if (queued.length > 1) queued.sort((x, y) => compareComposite(x[0], y[0]));
      for (const item of queued) stepEvents.push(item);
    }
    if (hasDue) {
      flushLockedFinish();
      const list = Array.from(dueFinished);
      dueFinished.clear();
      for (let i = 0; i < list.length; i++) {
        const entry = list[i];
        if (entry.a.timerGen !== entry.gen) continue;
        updateFinished(entry.a, false, true);
        if (entry.a.timerGen === entry.gen + 1 && playStateOf(entry.a) === 'running') {
          const left = (entry.target - currentTimeOf(entry.a)) / entry.a.rate;
          if (left >= 0 && left < 1) {
            schedule(1, () => {
              if (entry.a.timerGen === entry.gen + 1) {
                dueFinished.add({ a: entry.a, gen: entry.gen + 1, target: entry.target });
                native.requestRenderingUpdate();
              }
            });
          }
        }
      }
    }
    collectReplacementCandidates();
    if (replaceTriggers.size > 0) {
      const list = [...replaceTriggers];
      replaceTriggers.clear();
      for (const t of list) if (t.effect) removeReplaced(t);
    }
    if (stepEvents.length > 1) {
      stepEvents.sort((x, y) => {
        const tx = x[2] ?? Infinity;
        const ty = y[2] ?? Infinity;
        if (tx !== ty) return tx - ty;
        return compareComposite(x[0], y[0]);
      });
    }
    const batch = stepEvents.concat(stepRemoves);
    stepEvents = prevStep;
    stepRemoves = prevRemoves;
    if (batch.length > 0) {
      microtask(() => {
        for (const [t, ev] of batch) apply(dispatch, t.self, [ev]);
      });
    }
  }

  // One timer at the moment a playing animation reaches its end (or start,
  // backwards), so its finished state updates in the rendering update's Step 11
  // (before Step 14 animation frame callbacks).
  function plan(a) {
    const gen = ++a.timerGen;
    if (a.pending !== null || a.holdTime !== null || a.startTime === null || a.rate === 0) return;
    // (A progress-based timeline moves with scrolling, not with time.)
    if (progressBased(a)) return;
    const ct = currentTimeOf(a);
    if (ct === null) return;
    const target = a.rate > 0 ? endOf(a) : 0;
    const ms = (target - ct) / a.rate;
    if (!(ms >= 0) || ms === Infinity) return;
    schedule(ms, () => {
      if (a.timerGen !== gen) return;
      if (native.requestRenderingUpdate()) {
        dueFinished.add({ a, gen, target });
      } else {
        updateFinished(a, false, false);
        if (a.timerGen === gen + 1 && playStateOf(a) === 'running') {
          const left = (target - currentTimeOf(a)) / a.rate;
          if (left >= 0 && left < 1) schedule(1, () => { if (a.timerGen === gen + 1) updateFinished(a, false, false); });
        }
      }
    });
  }

  function timingChanged(a) {
    updateFinished(a, false, false);
    scheduleReplacementCheck(a);
  }

  function track(a) {
    // Disowned CSS animations/transitions join the free-animation order when first played/started.
    if (a.cssFreePending && playStateOf(a) !== 'idle') {
      a.seq = ++sequence;
      a.cssFreePending = false;
    }
    live.add(a.self);
  }

  function cancel(a) {
    // (A canceled animation is not attached to its trigger any more.)
    // CSS does not bind it again: a style change that re-applies `animation-trigger` leaves the
    // canceled animation alone (only a new animation object attaches; `cssFollow`).
    if (a.trigger) { if (a.trigger.css) a.triggerCancelled = true; unbindTrigger(a); }
    if (playStateOf(a) !== 'idle') {
      if (a.pending !== null) {
        cancelPending(a);
        applyPendingRate(a);
        settle(a.ready, abortError(), true);
        a.ready = deferred();
        settle(a.ready, a.self, false);
      }
      settle(a.finished, abortError(), true);
      a.finished = deferred();
      queueEvent(a, 'cancel', null);
    }
    a.holdTime = null;
    a.startTime = null;
    a.timerGen++;
    a.finishGen++;
    live.delete(a.self);
    if (a.isWorklet) {
      a.workletLocalTimes = a.workletEffects.map(() => null);
      workletAnimations.delete(a);
    }
    report(a);
  }

  // The effect is current or in effect: getAnimations() lists it.
  function isRelevant(a) {
    if (!a.effect || playStateOf(a) === 'idle' || a.replaceState === 'removed') return false;
    // (On a progress-based timeline it is current while not idle: the timeline moves either way
    // as the page scrolls; Web Animations 2, Chromium.)
    if (progressBased(a) || (a.scrollDriven && a.pending === 'play')) return true;
    const c = computedTimingOf(a.effect);
    if (c.activeTime !== null) return true;
    const rate = a.rate;
    return c.phase === 'active' || (c.phase === 'before' && rate > 0) || (c.phase === 'after' && rate < 0);
  }

  // Animations replaced by later finished, filling ones of the same target
  // (every property they animate covered) are removed (`remove` event)
  // unless persisted.
  function removeReplaced(trigger) {
    const target = trigger.effect && trigger.effect.target;
    if (!target) return;
    // (Of the same pseudo-element too: an effect on `::before` does not replace one on `::after`.)
    const pseudo = trigger.effect.pseudo ?? null;
    const list = [...live].map(o => animations.get(o)).filter(a =>
      a.effect && a.effect.target === target && (a.effect.pseudo ?? null) === pseudo &&
      playStateOf(a) === 'finished' && computedTimingOf(a.effect).activeTime !== null &&
      (a.replaceState === 'active' || a.replaceState === 'persisted' || a.cssOwner)).sort((x, y) => x.seq - y.seq);
    let wm = 'horizontal-tb', dir = 'ltr';
    try {
      const cs = computedStyle(target);
      if (cs) { wm = cs.writingMode || 'horizontal-tb'; dir = cs.direction || 'ltr'; }
    } catch {}
    const propsOf = a => {
      const set = new Set();
      const addProp = p => {
        const listP = native.physicalProperties(p, wm, dir);
        if (listP.length) { for (const ph of listP) set.add(ph); } else set.add(p);
      };
      for (const f of exposedFrames(a.effect)) {
        for (const v of f.values.values()) addProp(v.prop);
      }
      if (set.size === 0 && a.css === CSS_TRANSITION && a.cssName) addProp(a.cssName);
      return set;
    };
    const covered = new Set();
    const removed = [];
    for (let i = list.length - 1; i >= 0; i--) {
      const a = list[i];
      const props = propsOf(a);
      if (!a.cssOwner && a.replaceState === 'active' && i < list.length - 1 && props.size && [...props].every(p => covered.has(p))) {
        a.replaceState = 'removed';
        live.delete(a.self);
        report(a);
        removed.push(a);
      }
      for (const p of props) covered.add(p);
    }
    // The remove events go out in composite order, after the finish events of the same tick.
    for (let i = removed.length - 1; i >= 0; i--) {
      const a = removed[i], ct = currentTimeOf(a), tt = timelineTime(a.timeline);
      if (stepRemoves !== null) queueEvent(a, 'remove', ct, tt, stepRemoves);
      else schedule(0, () => queueEvent(a, 'remove', ct, tt));
    }
  }

  const HANDLERS = ['finish', 'cancel', 'remove'];
  // A time given to an animation (CSSNumberish): a percentage on a progress-based timeline, else
  // milliseconds (a CSSUnitValue in ms or s, or a number).
  function timeArg(a, v, what) {
    const unit = typeof CSSUnitValue === 'function' && v instanceof CSSUnitValue ? v.unit : null;
    if (progressBased(a)) {
      if (unit === 'percent') return v.value;
      throw new TypeError(`Failed to set the '${what}' property on 'Animation': CSSNumberish must be a percentage for progress-based animations.`);
    }
    if (unit === 'ms' || unit === 'number') return v.value;
    if (unit === 's') return v.value * 1000;
    if (unit !== null) throw new TypeError(`Failed to set the '${what}' property on 'Animation': Invalid unit`);
    return toDouble(v, what);
  }

  // Sets the current time (in the animation's units) as the `currentTime` setter does.
  function seekTo(a, seek) {
    silentlySetCurrentTime(a, seek);
    if (a.pending === 'pause') {
      a.holdTime = seek;
      applyPendingRate(a);
      a.startTime = null;
      cancelPending(a);
      settle(a.ready, a.self, false);
    }
    track(a);
    updateFinished(a, true, false);
  }

  class Animation extends ET {
    constructor(effect = null, timeline = undefined) {
      super();
      const tag = new.target && new.target.prototype && new.target.prototype[Symbol.toStringTag];
      if (tag) Object.defineProperty(this, Symbol.toStringTag, { value: tag, configurable: true });
      if (effect !== undefined && effect !== null && !(effects.has(effect))) {
        throw new TypeError("Failed to construct 'Animation': parameter 1 is not of type 'AnimationEffect'.");
      }
      if (timeline !== undefined && timeline !== null && !timelineStateOf(timeline)) {
        throw new TypeError("Failed to construct 'Animation': parameter 2 is not of type 'AnimationTimeline'.");
      }
      const a = {
        self: this, id: '', effect: null, timeline: timeline === undefined ? documentTimeline : timeline,
        startTime: null, holdTime: null, rate: 1, pendingRate: null, pending: null, pendingGen: 0, timerGen: 0,
        finishGen: 0, finishQueued: false, previousTime: null, ready: deferred(), finished: deferred(),
        replaceState: 'active', handlers: {}, triggerObj: null, seq: ++sequence,
      };
      settle(a.ready, this, false);
      animations.set(this, a);
      if (effect) setEffect(a, effects.get(effect));
    }
    get id() { return brand(animations, this, 'an Animation').id; }
    set id(v) { brand(animations, this, 'an Animation').id = String(v); }
    get effect() {
      const a = brand(animations, this, 'an Animation');
      return a.effect ? a.effect.object : null;
    }
    set effect(v) {
      const a = brand(animations, this, 'an Animation');
      a.scripted = true;
      if (v !== null && !effects.has(v)) throw new TypeError("The provided value is not of type 'AnimationEffect'.");
      override(a, 'effect');
      setEffect(a, v === null ? null : effects.get(v));
    }
    get timeline() { return brand(animations, this, 'an Animation').timeline; }
    set timeline(v) {
      const a = brand(animations, this, 'an Animation');
      a.scripted = true;
      if (v !== null && !timelineStateOf(v)) throw new TypeError("The provided value is not of type 'AnimationTimeline'.");
      override(a, 'timeline');
      if (v === a.timeline) return;
      // Web Animations 2 "setting the timeline of an animation": to or from a progress-based
      // timeline the animation's times are converted (a time becomes a progress, an
      // auto-aligned start time follows the timeline), as CSS sets it (`setTimelineOf`).
      if (progressBased(a) || timelineStateOf(v)?.scroll === true) {
        setTimelineOf(a, v);
        return;
      }
      a.timeline = v;
      if (a.startTime !== null) a.holdTime = null;
      // (A timeline cleared keeps the start time: the animation runs on with no current time until
      // a timeline gives it one; Chrome, WPT web-animations `setting-the-timeline-of-an-animation`.)
      updateFinished(a, false, false);
      scheduleReplacementCheck(a);
    }
    get startTime() {
      const a = brand(animations, this, 'an Animation');
      return progressBased(a) && a.startTime !== null ? percent(a.startTime) : a.startTime;
    }
    set startTime(v) {
      const a = brand(animations, this, 'an Animation');
      a.scripted = true;
      a.autoAlign = false;
      a.alignedStart = false;
      const start = v === null ? null : timeArg(a, v, 'startTime');
      const tt = timelineTime(a.timeline);
      if (tt === null && start !== null) a.holdTime = null;
      const previous = currentTimeOf(a);
      applyPendingRate(a);
      a.startTime = start;
      if (start !== null) a.holdTime = a.rate !== 0 ? null : previous;
      else a.holdTime = previous;
      if (a.pending !== null) {
        cancelPending(a);
        settle(a.ready, this, false);
      }
      track(a);
      updateFinished(a, true, false);
    }
    get currentTime() {
      const a = brand(animations, this, 'an Animation');
      const ct = currentTimeOf(a);
      return progressBased(a) && ct !== null ? percent(ct) : ct;
    }
    set currentTime(v) {
      const a = brand(animations, this, 'an Animation');
      a.scripted = true;
      a.autoAlign = false;
      a.alignedStart = false;
      seekTo(a, v === null ? null : timeArg(a, v, 'currentTime'));
    }
    get rangeStart() { return rangeValue(brand(animations, this, 'an Animation').rangeStart || 'normal'); }
    set rangeStart(v) {
      const a = brand(animations, this, 'an Animation');
      a.rangeStart = parseRange(v, false, 'rangeStart');
      a.scripted = true;
      override(a, 'rangeStart');
      rangeChanged(a);
      track(a);
    }
    get rangeEnd() { return rangeValue(brand(animations, this, 'an Animation').rangeEnd || 'normal'); }
    set rangeEnd(v) {
      const a = brand(animations, this, 'an Animation');
      a.rangeEnd = parseRange(v, true, 'rangeEnd');
      a.scripted = true;
      override(a, 'rangeEnd');
      rangeChanged(a);
      track(a);
    }
    get playbackRate() { return brand(animations, this, 'an Animation').rate; }
    set playbackRate(v) {
      const a = brand(animations, this, 'an Animation');
      a.scripted = true;
      const rate = toDouble(v, 'playbackRate');
      a.pendingRate = null;
      // A running animation on a progress-based timeline keeps its (auto-aligned) start time: its
      // current time scales with the rate, and a reversal reflects the start time within the
      // attachment range (Web Animations 2; WPT scroll-animations `scroll-timelines/
      // setting-playback-rate`).
      if (progressBased(a) && a.startTime !== null && a.pending === null) {
        if (a.rate !== 0 && rate !== 0 && (a.rate < 0) !== (rate < 0)) {
          const range = rangeOffsets(a) || [0, 100];
          a.startTime = range[0] + range[1] - a.startTime;
          a.holdTime = null;
        }
        a.rate = rate;
        track(a);
        updateFinished(a, false, false);
        return;
      }
      const previous = currentTimeOf(a);
      a.rate = rate;
      if (previous !== null) seekTo(a, previous);
      else updateFinished(a, false, false);
    }
    get playState() { return playStateOf(playbackState(this)); }
    get replaceState() { return brand(animations, this, 'an Animation').replaceState; }
    get pending() { return playbackState(this).pending !== null; }
    get ready() {
      const a = animations.get(this);
      if (!a) return Promise.reject(new TypeError("Illegal invocation: not an Animation"));
      if (a.cssOwner) native.flushPlayback();
      return a.ready.promise;
    }
    get finished() {
      const a = animations.get(this);
      if (!a) return Promise.reject(new TypeError("Illegal invocation: not an Animation"));
      if (a.cssOwner) native.flushPlayback();
      return a.finished.promise;
    }
    get trigger() { return brand(animations, this, 'an Animation').triggerObj ?? null; }
    set trigger(v) {
      const a = brand(animations, this, 'an Animation');
      if (v !== null && !triggers.has(v)) throw new TypeError("The provided value is not of type 'AnimationTrigger'.");
      if (a.trigger) unbindTrigger(a);
      a.triggerObj = v;
      if (v !== null) v.addAnimation(this, 'play');
    }
    get overallProgress() {
      const a = brand(animations, this, 'an Animation');
      const ct = currentTimeOf(a);
      if (!a.effect || ct === null) return null;
      const end = endOf(a);
      if (end === 0) return ct < 0 ? 0 : 1;
      if (end === Infinity) return 0;
      return Math.min(Math.max(ct / end, 0), 1);
    }
    play() { const a = scripted(playbackState(this)); play(a, true); override(a, 'playState'); }
    pause() { const a = scripted(playbackState(this)); pause(a); override(a, 'playState'); }
    finish() {
      const a = scripted(brand(animations, this, 'an Animation'));
      const rate = effectiveRate(a);
      if (rate === 0) throw invalidState('Cannot finish Animation with a playbackRate of 0.');
      if (rate > 0 && endOf(a) === Infinity) throw invalidState('Cannot finish Animation with an infinite target effect end.');
      applyPendingRate(a);
      const limit = a.rate > 0 ? endOf(a) : 0;
      silentlySetCurrentTime(a, limit);
      const tt = timelineTime(a.timeline);
      if (a.startTime === null && tt !== null) a.startTime = tt - limit / a.rate;
      if (a.pending === 'pause' && a.startTime !== null) {
        a.holdTime = null;
        cancelPending(a);
        settle(a.ready, this, false);
      }
      if (a.pending === 'play' && a.startTime !== null) {
        cancelPending(a);
        settle(a.ready, this, false);
      }
      track(a);
      updateFinished(a, true, true);
    }
    cancel() { cancel(scripted(brand(animations, this, 'an Animation'))); }
    reverse() {
      const a = scripted(brand(animations, this, 'an Animation'));
      if (timelineTime(a.timeline) === null) throw invalidState('Cannot reverse an animation with no active timeline');
      // (It overrides `animation-play-state` when it starts playing the animation, not when it only
      // turns one that runs around: CSS Animations 2 § 4.2; WPT css-animations `CSSAnimation-pausing`.)
      const wasRunning = playStateOf(a) === 'running';
      override(a, 'playState');
      const original = a.pendingRate;
      a.pendingRate = effectiveRate(a) === 0 ? 0 : -effectiveRate(a);
      try {
        play(a, true);
      } catch (e) {
        a.pendingRate = original;
        throw e;
      }
      if (wasRunning && a.overrides) a.overrides.delete('playState');
    }
    updatePlaybackRate(v) {
      const a = scripted(brand(animations, this, 'an Animation'));
      const rate = toDouble(v, 'playbackRate');
      const previous = playStateOf(a);
      a.pendingRate = rate;
      if (a.pending !== null) return;
      if (previous === 'idle' || previous === 'paused' || currentTimeOf(a) === null) {
        applyPendingRate(a);
        updateFinished(a, false, false);
      } else if (previous === 'finished') {
        const tt = timelineTime(a.timeline);
        const unconstrained = tt !== null && a.startTime !== null ? (tt - a.startTime) * a.rate : null;
        if (rate === 0) a.startTime = tt;
        else if (unconstrained !== null) a.startTime = tt - unconstrained / rate;
        applyPendingRate(a);
        updateFinished(a, false, false);
      } else {
        play(a, false);
      }
    }
    persist() {
      const a = brand(animations, this, 'an Animation');
      const wasRemoved = a.replaceState === 'removed';
      if (wasRemoved) track(a);
      a.replaceState = 'persisted';
      if (wasRemoved) report(a);
    }
    commitStyles() {
      const a = brand(animations, this, 'an Animation');
      const effect = a.effect;
      if (!effect || !effect.keyframe) return;
      if (effect.pseudo !== null) {
        throw new DOMEx('Target pseudo-element is not writable.', 'NoModificationAllowedError');
      }
      const target = effect.target;
      if (!target) return;
      if (!(target instanceof HTMLElement || (typeof SVGElement === 'function' && target instanceof SVGElement))) {
        throw new DOMEx('Target element does not have a style attribute.', 'NoModificationAllowedError');
      }
      if (!isConnected(target)) {
        throw invalidState('Target element is not rendered.');
      }
      for (let p = target; p && p.nodeType === 1; p = p.parentElement) {
        if (underlying(p, 'display') === 'none') {
          throw invalidState('Target element is not rendered.');
        }
      }
      if (a.cssOwner || a.css !== undefined) native.flushPlayback();
      // Flush any pending style changes before temporarily adjusting the animation stack, so
      // style change events (transitions) observe the pre-commit styles cleanly.
      const cs = computedStyle(target);
      if (computedGetPropertyValue === undefined) computedGetPropertyValue = getProto(cs).getPropertyValue;
      let wm = 'horizontal-tb', dir = 'ltr';
      try {
        wm = cs.writingMode || 'horizontal-tb';
        dir = cs.direction || 'ltr';
        apply(computedGetPropertyValue, cs, ['display']);
      } catch {}
      // Temporarily suppress animations higher in composite order than `a`, and allow endpoint
      // fills at [beforeActive, activeAfter] boundaries on animations up to `a` so the engine's
      // computed style gives the exact composited & resolved value up to `a`.
      const saved = [];
      const suppressed = [];
      const candidates = new Set(live);
      candidates.add(a.self);
      for (const o of candidates) {
        const st = animations.get(o);
        if (!st || !st.effect || st.effect.target !== target || (st.effect.pseudo ?? null) !== null) continue;
        if (compareComposite(st, a) > 0) {
          if (st.key !== undefined) {
            suppressed.push(st);
            reportState(st.key, null);
          }
          continue;
        }
        const e = st.effect;
        const lt = computedTimingOf(e).localTime;
        if (lt === null) continue;
        const t = timingOn(e);
        const active = activeDuration(t);
        const end = endTime(t);
        const beforeActive = Math.max(Math.min(t.delay, end), 0);
        const activeAfter = Math.max(Math.min(t.delay + active, end), 0);
        const needFill = lt >= beforeActive && lt <= activeAfter && (e.timing.fill === 'none' || e.timing.fill === 'auto');
        const needRevive = st === a && st.replaceState === 'removed';
        if (needFill || needRevive) {
          saved.push([st, e.timing.fill, st.replaceState]);
          if (needFill) e.timing = { ...e.timing, fill: 'both' };
          if (needRevive) st.replaceState = 'active';
          report(st);
        }
      }
      const style = inlineStyle(target);
      const writes = [];
      try {
        const physProps = new Set();
        for (const f of effect.frames) {
          for (const { prop } of f.values.values()) {
            const listP = native.physicalProperties(prop, wm, dir);
            if (listP.length) {
              for (const ph of listP) physProps.add(ph);
            } else {
              physProps.add(prop);
            }
          }
        }
        for (const prop of physProps) {
          const sampled = native.computedList(target, prop);
          let committed;
          if (prop === 'transform') {
            if (sampled !== null && sampled !== 'none'
                && !sampled.includes('interpolatematrix(')
                && !sampled.includes('accumulatematrix(')) {
              committed = sampled;
            } else {
              committed = apply(computedGetPropertyValue, cs, ['transform']) || 'none';
            }
          } else {
            committed = (sampled !== null && sampled !== '') ? sampled : apply(computedGetPropertyValue, cs, [prop]);
          }
          writes.push([prop, committed]);
        }
      } finally {
        for (const [st, fill, replaceState] of saved) {
          st.effect.timing = { ...st.effect.timing, fill };
          st.replaceState = replaceState;
          report(st);
        }
        for (const st of suppressed) report(st);
      }
      const pending = [];
      for (const [prop, val] of writes) {
        if (apply(getPropertyValue, style, [prop]) === val && apply(getPropertyPriority, style, [prop]) === '') continue;
        pending.push([prop, val]);
      }
      if (pending.length === 1) {
        apply(setProperty, style, pending[0]);
      } else if (pending.length > 1) {
        const doc = ownerDocumentGetter(target);
        let batched = false;
        if (doc && cssTextDesc && createElementNS) {
          try {
            const scratch = htmlInlineStyle(apply(createElementNS, doc, ['http://www.w3.org/1999/xhtml', 'div']));
            apply(cssTextDesc.set, scratch, [apply(cssTextDesc.get, style, [])]);
            for (const [prop, val] of pending) apply(setProperty, scratch, [prop, val]);
            apply(cssTextDesc.set, style, [apply(cssTextDesc.get, scratch, [])]);
            batched = true;
          } catch {}
        }
        if (!batched) {
          for (const p of pending) apply(setProperty, style, p);
        }
      }
    }
  }
  for (const type of HANDLERS) {
    const propName = 'on' + type;
    const desc = Object.getOwnPropertyDescriptor({
      get [propName]() { const h = brand(animations, this, 'an Animation').handlers[type]; return h ? h.fn : null; },
      set [propName](v) {
        const a = brand(animations, this, 'an Animation');
        const fn = isObject(v) ? v : null;
        if (!a.handlers[type]) {
          if (fn === null) return;
          const slot = a.handlers[type] = { fn };
          const self = this;
          apply(addListener, this, [type, function (e) {
            if (typeof slot.fn === 'function') return apply(slot.fn, self, [e]);
          }]);
        }
        a.handlers[type].fn = fn;
      },
    }, propName);
    desc.enumerable = true;
    desc.configurable = true;
    Object.defineProperty(Animation.prototype, propName, desc);
  }
  Object.defineProperty(Animation.prototype, Symbol.toStringTag, { value: 'Animation', configurable: true });

  // Script controls the animation: a CSS animation or transition follows its
  // object's state from now on (reported).
  function scripted(a) {
    a.scripted = true;
    return a;
  }
  // Script set one of a CSS animation's properties: CSS no longer overrides that one (CSS
  // Animations 2 § 4.2: `playState` after play() or pause(), `timeline`, `rangeStart`/`rangeEnd`,
  // `effect`, a timing property after updateTiming()); its other properties still follow CSS.
  function override(a, what) {
    (a.overrides || (a.overrides = new Set())).add(what);
    return a;
  }

  function cssPhaseForEvent(a) {
    if (playStateOf(a) === 'idle') return 'idle';
    if (!a.effect) return a.startTime !== null || a.holdTime !== null ? 'after' : 'idle';
    const c = computedTimingOf(a.effect);
    return c.phase === 'none' ? 'idle' : c.phase;
  }

  function setEffect(a, effect) {
    if (a.effect === effect) return;
    const trackCssEvents = (a.css === CSS_ANIMATION || a.css === CSS_TRANSITION) && a.cssId != null && !a.scrollDriven;
    const wasPhase = trackCssEvents ? cssPhaseForEvent(a) : null;
    if (effect && effect.animation && effect.animation !== a) {
      const other = effect.animation;
      other.effect = null;
      updateFinished(other, false, false);
    }
    if (a.effect) a.effect.animation = null;
    a.effect = effect;
    if (effect) effect.animation = a;
    updateFinished(a, false, false);
    if (trackCssEvents && !effect && wasPhase === 'active') {
      const prefix = a.css === CSS_TRANSITION ? 'transition' : 'animation';
      native.fireCssEvent(a.cssId, prefix + 'end');
    }
    // A new effect that is finished and fills replaces what it covers, at the next "update
    // animations and send events" (and may itself be replaced by what already covers it).
    if (effect && playStateOf(a) === 'finished') replaceAtNextFrame(a);
  }

  // CSSAnimation and CSSTransition: the CSS animations and transitions the
  // engine keeps (animation_events.rs), made when getAnimations() first
  // lists them. Their effects have the CSS timing and no keyframes: the
  // engine samples the CSS keyframes (or the transition's values) itself, by
  // its own timeline until script controls the object, by the object's
  // state after.
  const CSS_TRANSITION = 0, CSS_ANIMATION = 1;
  const cssRuns = new Map();
  function playbackState(object) {
    const a = brand(animations, object, 'an Animation');
    if (a.cssOwner) native.flushPlayback();
    return a;
  }
  class CSSAnimation extends Animation {
    constructor() { throw illegal(); }
    get animationName() { return brand(animations, this, 'a CSSAnimation').cssName; }
  }
  class CSSTransition extends Animation {
    constructor() { throw illegal(); }
    get transitionProperty() { return brand(animations, this, 'a CSSTransition').cssName; }
  }
  // The timeline of a scroll-driven CSS animation (`animation-timeline`, serialized): an anonymous
  // `scroll()` or `view()` timeline, or the scroll or view timeline a name declares on the target
  // or an ancestor; `null` (inactive) when none does.
  const isScrollContainer = el => {
    const cs = computedStyle(el);
    return /^(auto|scroll|hidden)$/.test(cs.overflowX) || /^(auto|scroll|hidden)$/.test(cs.overflowY);
  };
  // Whether `cs`'s element is the containing block of `position` descendants.
  const containsPositioned = (cs, position) => {
    if (position === 'absolute' && cs.position !== 'static') return true;
    return cs.transform !== 'none' || cs.perspective !== 'none' || cs.filter !== 'none' || /layout|paint|strict|content/.test(cs.contain) ||
      /transform|perspective|filter/.test(cs.willChange);
  };
  function cssTimeline(text, target, pseudo) {
    const t = String(text).trim();
    const axisIn = s => (/\b(inline|x|y)\b/.exec(s) || ['block'])[0];
    let m = /^scroll\((.*)\)$/.exec(t);
    if (m) {
      const args = m[1];
      const axis = axisIn(args);
      if (/\bself\b/.test(args)) return new ScrollTimeline({ source: target, axis });
      if (/\broot\b/.test(args)) return new ScrollTimeline({ source: scrollingElement(), axis });
      // `nearest`: the engine finds the scroll container (and so does again after a style change).
      const timeline = new ScrollTimeline({ source: target, axis });
      const st = timelines.get(timeline);
      st.nearest = true;
      // (A pseudo-element's: its box, 2 `::before`, 3 `::after`.)
      const code = ({ '::before': 2, ':before': 2, '::after': 3, ':after': 3 })[pseudo];
      if (code) st.subjectPseudo = code;
      return timeline;
    }
    m = /^view\((.*)\)$/.exec(t);
    if (m) {
      const args = m[1].replace(/\b(block|inline|x|y)\b/, '').trim();
      const timeline = new ViewTimeline({ subject: target, axis: axisIn(m[1]), inset: args === '' ? 'auto' : args });
      // (A pseudo-element's `view()`: the pseudo-element's box is the subject; 2 `::before`, 3 `::after`.)
      const code = ({ '::before': 2, ':before': 2, '::after': 3, ':after': 3 })[pseudo];
      if (code) timelines.get(timeline).subjectPseudo = code;
      return timeline;
    }
    if (t.startsWith('--')) {
      const pcode = pseudo === '::before' || pseudo === ':before' ? 2 : pseudo === '::after' || pseudo === ':after' ? 3 : 0;
      const d = namedTimeline(target, pcode, t);
      if (d) return timelineOf({ el: d[0], pseudo: d[1], scroll: d[2], axis: d[3], inset: d[4] });
      return null;
    }
    return null;
  }
  // An element's parent, across a shadow root's boundary to its host.
  function parentOf(el) {
    if (el.parentElement !== null) return el.parentElement;
    const root = apply(getRootNode, el, []);
    return root && root.host ? root.host : null;
  }
  // The timeline `name` that `el` (or its `pseudo`-element) declares itself, as
  // `{pseudo, el, scroll, axis, inset}`; null when it declares none of that name.
  function declaredTimeline(el, pseudo, name) {
    let cs;
    try { cs = pseudo ? computedStyle(el, pseudo) : computedStyle(el); } catch { return null; }
    const names = v => String(v || '').split(',').map(x => x.trim());
    const scrollNames = names(cs.getPropertyValue('scroll-timeline-name'));
    let i = scrollNames.lastIndexOf(name);
    if (i >= 0) {
      const axes = names(cs.getPropertyValue('scroll-timeline-axis'));
      return { pseudo, el, scroll: true, axis: axes[i % axes.length] || 'block' };
    }
    const viewNames = names(cs.getPropertyValue('view-timeline-name'));
    i = viewNames.lastIndexOf(name);
    if (i >= 0) {
      const axes = names(cs.getPropertyValue('view-timeline-axis'));
      const insets = names(cs.getPropertyValue('view-timeline-inset'));
      return { pseudo, el, scroll: false, axis: axes[i % axes.length] || 'block', inset: insets[i % insets.length] || 'auto' };
    }
    return null;
  }
  function hasTimelineScope(el, name) {
    let scope = '';
    try { scope = String(computedStyle(el).getPropertyValue('timeline-scope') || ''); } catch {}
    return scope.split(',').some(x => { const s = x.trim(); return s === name || s === 'all'; });
  }
  function scopedLastDeclaration(scope, name) {
    let last = null;
    const visit = el => {
      if (el !== scope) {
        if (hasTimelineScope(el, name)) return;
        const d = declaredTimeline(el, null, name);
        if (d) last = d;
      }
      for (const pseudo of ['::before', '::after']) {
        const d = declaredTimeline(el, pseudo, name);
        if (d) last = d;
      }
      if (el.shadowRoot) for (const c of el.shadowRoot.children) visit(c);
      for (const c of el.children) visit(c);
    };
    visit(scope);
    return last;
  }
  const namedTimelines = new WeakMap();
  // The timeline object of a declaration. (A pseudo-element's timeline reports its originating
  // element as the source or subject, as browsers do: the pseudo-element is never exposed.)
  function timelineOf(d) {
    let map = namedTimelines.get(d.el);
    if (!map) { map = new Map(); namedTimelines.set(d.el, map); }
    const key = `${d.pseudo || ''}|${d.scroll ? 's' : 'v'}|${d.axis}|${d.inset || ''}`;
    const existing = map.get(key);
    if (existing) return existing;
    let timeline;
    if (d.scroll) timeline = new ScrollTimeline({ source: d.el, axis: d.axis });
    else {
      timeline = new ViewTimeline({ subject: d.el, axis: d.axis, inset: d.inset });
      const code = ({ '::before': 2, '::after': 3 })[d.pseudo];
      if (code) timelines.get(timeline).subjectPseudo = code;
    }
    map.set(key, timeline);
    return timeline;
  }
  function cssRun([id, target, transition, name, start, delay, duration, iterations, direction, fill, easing, held, pseudo, timelineText, trigger, keyframeEasing, generation, composition]) {
    // The engine hands over computed easings; one it could not compute is
    // the initial `ease`, as an easing invalid at computed-value time is.
    let parsed;
    try { parsed = parseEasing(easing); } catch { parsed = parseEasing('ease'); }
    const timing = { delay, duration, iterations, fill, direction, easing: parsed.text };
    if (composition && COMPOSITES.includes(composition)) timing.composite = composition;
    // (A run on the target's `::before`/`::after`: its effect's pseudo-element.)
    if (pseudo !== null && pseudo !== undefined) timing.pseudoElement = pseudo;
    const scrollDriven = timelineText !== null && timelineText !== undefined;
    if (scrollDriven && timing.duration === 0) timing.duration = 'auto';
    const [timelineValue, rangeStartText, rangeEndText] = scrollDriven ? timelineText : [null, 'normal', 'normal'];
    const effect = new KeyframeEffect(target, null, timing);
    // (A view-transition pseudo-element's run has no id: its transition root keeps its keyframes.)
    const viewPseudo = typeof pseudo === 'string' && pseudo.startsWith('::view-transition');
    if (!transition && (viewPseudo || (id != null && !pseudo))) effects.get(effect).cssFrameSource = { target, name, easing: keyframeEasing, pseudo: viewPseudo ? pseudo : undefined };
    if (transition && id != null) {
      const frames = native.transitionFrames(id).map(([offset, property, value]) => {
        const member = keyframeMember(property);
        return { offset, [member]: value };
      });
      effects.get(effect).cssFrames = processKeyframes(frames);
    }
    // A scroll-driven one: on its scroll or view timeline, its `auto` duration filling it, its
    // start time at the timeline's start.
    const timeline = scrollDriven ? cssTimeline(timelineValue, target, pseudo) : documentTimeline;
    const object = Reflect.construct(Animation, [effect, timeline], transition ? CSSTransition : CSSAnimation);
    const a = animations.get(object);
    a.css = transition ? CSS_TRANSITION : CSS_ANIMATION;
    a.cssName = name;
    a.cssId = id;
    // A transition's generation: the style change event that started it (one event's
    // transitions share it, and list by property name; two events in one task differ).
    a.cssGeneration = generation;
    a.cssOwner = id == null ? null : target;
    a.cssPaused = held !== null;
    a.cssPseudoOrder = pseudo === '::marker' ? 1 : pseudo === '::before' ? 2 : pseudo === '::after' ? 3 : 0;
    a.cssTimelineKey = scrollDriven ? timelineText[0] : null;
    if (trigger !== null && trigger !== undefined && !scrollDriven) {
      armTrigger(a, trigger, held);
      return object;
    }
    if (scrollDriven) {
      a.scrollDriven = true;
      // (Its `animation-range`, as the engine places it.)
      try { a.rangeStart = parseRange(rangeStartText, false, 'rangeStart'); } catch { a.rangeStart = 'normal'; }
      try { a.rangeEnd = parseRange(rangeEndText, true, 'rangeEnd'); } catch { a.rangeEnd = 'normal'; }
      const timelineNow = timeline !== null ? timelineTime(timeline) : null;
      a.startTime = timelineNow !== null ? (rangeOffsets(a) || [0, 100])[0] : null;
      a.holdTime = held !== null && a.startTime !== null ? null : (a.startTime === null && timelineValue === 'none' ? 0 : null);
      a.ready = deferred();
      if (held !== null) {
        // `animation-play-state: paused` from the start (CSS Animations 2 § 4.2): paused at the
        // time the timeline is at now, with no start time, so that scrolling does not move it.
        a.holdTime = timelineNow !== null ? timelineNow - a.startTime : 0;
        a.startTime = null;
        a.pending = null;
        a.cssHeld = true;
        settle(a.ready, object, false);
      } else if (a.startTime !== null) settle(a.ready, object, false); else { a.pending = null; schedulePending(a, 'play'); a.autoAlign = true; }
      track(a);
      updateFinished(a, false, false);
      return object;
    }
    // As the engine's timeline: started then, or held by
    // `animation-play-state: paused`. One the style started this frame
    // waits for the frame to start it (play-pending, its time held at 0),
    // as a CSS animation or transition that starts does: listed by
    // getAnimations() however short it is, `ready` once it runs.
    const age = now() - start;
    // (When the engine's timeline ends: `endedWhilePending`.)
    a.cssStart = start;
    a.cssEnd = start + delay + duration * iterations;
    if (held !== null) {
      a.startTime = null;
      a.holdTime = held;
    } else if (age < FRAME_MS) {
      a.startTime = null;
      a.holdTime = 0;
      a.ready = deferred();
      schedulePending(a, 'play', id == null ? undefined : start);
    } else {
      a.startTime = start;
      a.holdTime = null;
    }
    track(a);
    updateFinished(a, true, false);
    return object;
  }
  // ----- animation triggers (CSS Animations 2 `animation-trigger`, `timeline-trigger`) ----
  // pyro: an animation attached to a timeline trigger (a CSS animation whose `animation-trigger`
  // names one, or one script gave to `TimelineTrigger.addAnimation()`) waits, held just before its
  // start (a CSS one: its backwards fill shows) or paused at 0, until the trigger's timeline enters
  // the trigger's activation range: then its first action runs; leaving the active range (the
  // `auto` one is the activation range) runs its second. Actions: play, play-once, play-forwards,
  // play-backwards, pause, reset, replay, none. The trigger keeps controlling the animation until
  // it is canceled (script), its CSS binding changes, or its trigger is gone.
  //
  // A trigger unit is one trigger's state (`idle`, `active`, `inactive`: entered the activation
  // range and not left the active range since) with the animations attached to it: a script
  // `TimelineTrigger`'s, or one CSS animation's own resolution of the trigger it names (the
  // engine hands over the element declaring it and its computed values: `trigger-scope` decides
  // which, `animation_events.rs` `resolve_trigger`).
  const triggerUnits = new Set();
  let triggerListening = false;
  const TRIGGER_ACTIONS = ['none', 'play', 'play-once', 'play-forwards', 'play-backwards', 'pause', 'reset', 'replay'];
  const isTimeBased = timeline => timeline === null || timelineStateOf(timeline)?.scroll !== true;
  function newTriggerUnit(spec) {
    return { spec, state: 'idle', members: [] };
  }
  // A trigger's timeline and ranges as texts (`as` .. `ve`: activation start and end, active
  // start and end): `{ timeline, range, exitRange }` with ranges as `parseRange` reads them.
  // An activation range left `normal` is the active range when that is given, and the active
  // range left `auto` is the activation range (css-animations-2 `timeline-trigger`).
  function triggerSpec(timeline, as, ae, vs, ve) {
    const parse = (text, isEnd) => {
      try { return parseRange(text, isEnd, isEnd ? 'rangeEnd' : 'rangeStart'); } catch { return 'normal'; }
    };
    const startText = as === 'normal' && vs !== 'auto' ? vs : as;
    const endText = ae === 'normal' && ve !== 'auto' ? ve : ae;
    const exitStart = vs === 'auto' ? startText : vs;
    const exitEnd = ve === 'auto' ? endText : ve;
    return {
      timeline,
      range: [parse(startText, false), parse(endText, true)],
      exitRange: [parse(exitStart, false), parse(exitEnd, true)],
    };
  }
  // A CSS trigger's spec: `decl` is `[name, source, as, ae, vs, ve]` (computed values) and `source`
  // the element declaring the trigger. A `none` source has no timeline (the trigger never trips),
  // `auto` is the document timeline (it trips at once).
  function cssTriggerSpec(decl, source) {
    const [, text, as, ae, vs, ve] = decl;
    let timeline;
    if (text === 'none') timeline = null;
    else if (text === 'auto') timeline = documentTimeline;
    else timeline = cssTimeline(text, source, null);
    return { ...triggerSpec(timeline, as, ae, vs, ve), target: source };
  }
  function triggerWithin(spec, [rs, re]) {
    if (isTimeBased(spec.timeline)) return true;
    const now = timelineTime(spec.timeline);
    if (now === null) return false;
    const r = rangeOffsets({ timeline: spec.timeline, rangeStart: rs, rangeEnd: re, rangeTarget: spec.target }) || [0, 100];
    return now >= r[0] && now <= r[1];
  }
  // Detaches `a` from its trigger, leaving it as it is.
  function unbindTrigger(a) {
    const tr = a.trigger;
    if (!tr) return;
    a.trigger = null;
    const unit = tr.unit;
    unit.members = unit.members.filter(m => m !== a);
    if (unit.members.length === 0) triggerUnits.delete(unit);
  }
  function listenForTriggers() {
    if (!triggerListening) {
      triggerListening = true;
      // (At each scroll event, as a frame's timeline snapshot sees the position: a scroll and
      // the scroll back in between are two transitions.)
      apply(addListener, globalThis, ['scroll', () => evaluateTriggers(), { capture: true, passive: true }]);
    }
    // (At the next frame: its timeline has the layout then.)
    if (requestFrame !== null) apply(requestFrame, globalThis, [evaluateTriggers]); else schedule(16, evaluateTriggers);
  }
  function armTrigger(a, [actionsText, source, decl, paused], held, fresh = true) {
    unbindTrigger(a);
    const words = actionsText.trim().split(/\s+/).slice(1);
    let spec = null;
    if (decl !== null && decl !== undefined && source) {
      try { spec = cssTriggerSpec(decl, source); } catch { spec = null; }
    }
    const unit = newTriggerUnit(spec);
    a.trigger = { unit, enter: words[0] || 'play', exit: words[1] || 'none', once: false, css: true, cssPaused: !!paused, pausedByCss: false };
    a.triggerKey = JSON.stringify([actionsText, decl]);
    a.triggerSource = source;
    a.scripted = true;
    override(a, 'playState');
    // Untriggered: just before its start (Chromium shows only its backwards fill). (An animation
    // bound anew, to another trigger or to none, is as it is.)
    if (fresh) {
      a.startTime = null;
      a.holdTime = held !== null && held < 0 ? held : -1e-6;
      track(a);
      updateFinished(a, true, false);
    }
    unit.members.push(a);
    triggerUnits.add(unit);
    evaluateTriggers();
    listenForTriggers();
  }
  function evaluateTriggers() {
    pushScroll();
    for (const unit of [...triggerUnits]) {
      // (A CSS animation whose target left the document no longer waits for its trigger.)
      unit.members = unit.members.filter(a => a.trigger && a.trigger.unit === unit && (!a.trigger.css || (a.effect && isConnected(a.effect.target))));
      if (unit.members.length === 0) { triggerUnits.delete(unit); continue; }
      stepTrigger(unit);
    }
  }
  function stepTrigger(unit) {
    const spec = unit.spec;
    if (!spec || spec.timeline === null) return;
    // (An inactive timeline, a view timeline whose subject left the document, has no position: it
    // neither enters nor leaves a range.)
    if (!isTimeBased(spec.timeline) && timelineTime(spec.timeline) === null) return;
    if (unit.state !== 'active' && triggerWithin(spec, spec.range)) {
      unit.state = 'active';
      for (const a of [...unit.members]) fireTrigger(a, 'enter');
    } else if (unit.state === 'active' && !triggerWithin(spec, spec.exitRange)) {
      unit.state = 'inactive';
      for (const a of [...unit.members]) fireTrigger(a, 'exit');
    }
  }
  function fireTrigger(a, which) {
    const tr = a.trigger;
    if (!tr) return;
    if (which === 'enter' && a.holdTime === -1e-6) a.holdTime = 0;
    runTriggerAction(a, tr[which]);
  }
  function runTriggerAction(a, action) {
    const tr = a.trigger;
    const state = playStateOf(a);
    // (`animation-play-state: paused` holds a CSS animation: its trigger's actions that play it
    // wait until the style runs it again.)
    if (tr.cssPaused && /^play|^replay/.test(action)) {
      if (action === 'replay') silentlySetCurrentTime(a, effectiveRate(a) < 0 ? endOf(a) : 0);
      return;
    }
    // (Played again from a finished or idle state only where the action says: a finished
    // animation stays finished for `play`, `play-once` and the direction it already plays.)
    const run = () => { play(a, state === 'idle'); };
    switch (action) {
      case 'play':
        if (state !== 'finished') run();
        break;
      case 'play-once':
        if (!tr.once) {
          tr.once = true;
          if (state !== 'finished') run();
        }
        break;
      case 'play-forwards':
        if (effectiveRate(a) < 0) { a.pendingRate = -effectiveRate(a); run(); }
        else if (state !== 'finished') run();
        break;
      case 'play-backwards':
        if (effectiveRate(a) > 0) { a.pendingRate = -effectiveRate(a); run(); }
        else if (state !== 'finished') run();
        break;
      case 'pause': pause(a); break;
      case 'reset':
        pause(a);
        silentlySetCurrentTime(a, effectiveRate(a) < 0 ? endOf(a) : 0);
        updateFinished(a, true, false);
        break;
      case 'replay':
        silentlySetCurrentTime(a, effectiveRate(a) < 0 ? endOf(a) : 0);
        play(a, false);
        break;
      default: break;
    }
  }

  // `TimelineTrigger`: a trigger script makes (Web Animations 2 `AnimationTrigger`): one range of a
  // timeline, to `addAnimation()` animations to.
  const triggers = new WeakMap();
  // A range of a trigger's init as text (`null`: not given; `auto` where the active range allows it).
  const rangeText = (v, isEnd, auto, what) => {
    if (v === undefined) return null;
    if (typeof CSSKeywordValue === 'function' && v instanceof CSSKeywordValue) v = v.value;
    if (typeof v === 'string' && auto && v.trim().toLowerCase() === 'auto') return 'auto';
    const parsed = parseRange(v, isEnd, what);
    if (parsed === 'normal') return 'normal';
    const offset = parsed.offset[1] === 'calc'
      ? `calc(${parsed.offset[0]}% + ${parsed.offset[2]}px)`
      : `${parsed.offset[0]}${parsed.offset[1] === 'percent' ? '%' : 'px'}`;
    return parsed.rangeName === null ? offset : `${parsed.rangeName} ${offset}`;
  };
  const triggerActionOf = (v, what) => {
    const text = String(v);
    if (!TRIGGER_ACTIONS.includes(text)) {
      throw new TypeError(`Failed to execute 'addAnimation' on 'TimelineTrigger': The provided value '${text}' is not a valid enum value of type ${what}.`);
    }
    return text;
  };
  class TimelineTrigger {
    constructor(ranges) {
      const self = Reflect.construct(Object, [], new.target);
      let list = [];
      if (ranges !== undefined) {
        if (!isObject(ranges) || typeof ranges[Symbol.iterator] !== 'function') {
          throw new TypeError("Failed to construct 'TimelineTrigger': The provided value cannot be converted to a sequence.");
        }
        list = [...ranges];
      }
      if (list.length > 1) throw new TypeError("Failed to construct 'TimelineTrigger': Only one timeline range is supported.");
      const parsed = list.map(init => {
        if (!isObject(init)) throw new TypeError("Failed to construct 'TimelineTrigger': The provided value is not of type 'TimelineTriggerRange'.");
        let timeline = documentTimeline;
        if (init.timeline !== undefined && init.timeline !== null) {
          if (!timelines.has(init.timeline)) throw new TypeError("Failed to construct 'TimelineTrigger': Failed to read the 'timeline' property: The provided value is not of type 'AnimationTimeline'.");
          timeline = init.timeline;
        }
        const given = {
          as: rangeText(init.activationRangeStart, false, false, 'activationRangeStart'),
          ae: rangeText(init.activationRangeEnd, true, false, 'activationRangeEnd'),
          vs: rangeText(init.activeRangeStart, false, true, 'activeRangeStart'),
          ve: rangeText(init.activeRangeEnd, true, true, 'activeRangeEnd'),
        };
        const as = given.as === null ? 'normal' : given.as, ae = given.ae === null ? 'normal' : given.ae;
        const vs = given.vs === null ? 'auto' : given.vs, ve = given.ve === null ? 'auto' : given.ve;
        // (As read back: the activation range left out is the active range, and the other way.)
        const view = Object.freeze({
          timeline,
          activationRangeStart: given.as === null && vs !== 'auto' ? vs : as,
          activationRangeEnd: given.ae === null && ve !== 'auto' ? ve : ae,
          activeRangeStart: given.vs === null && as !== 'normal' ? as : vs,
          activeRangeEnd: given.ve === null && ae !== 'normal' ? ae : ve,
        });
        return { timeline, as, ae, vs, ve, view };
      });
      const spec = parsed.length === 0 ? null : triggerSpec(parsed[0].timeline, parsed[0].as, parsed[0].ae, parsed[0].vs, parsed[0].ve);
      triggers.set(self, { ranges: Object.freeze(parsed.map(r => r.view)), unit: newTriggerUnit(spec) });
      return self;
    }
    get ranges() { return brand(triggers, this, 'a TimelineTrigger').ranges; }
    addAnimation(animation, enter, exit) {
      const data = brand(triggers, this, 'a TimelineTrigger');
      const a = animations.get(animation);
      if (!a) throw new TypeError("Failed to execute 'addAnimation' on 'TimelineTrigger': parameter 1 is not of type 'Animation'.");
      if (enter === undefined) throw new TypeError("Failed to execute 'addAnimation' on 'TimelineTrigger': 2 arguments required, but only 1 present.");
      const enterAction = triggerActionOf(enter, 'AnimationAction');
      const exitAction = exit === undefined ? 'none' : triggerActionOf(exit, 'AnimationAction');
      const unit = data.unit;
      if (a.trigger && a.trigger.unit !== unit) {
        throw new DOMEx('The animation is already attached to another trigger.', 'NotSupportedError');
      }
      if (a.trigger) {
        // (Attached to this one already: its actions change.)
        a.trigger.enter = enterAction;
        a.trigger.exit = exitAction;
        return;
      }
      a.trigger = { unit, enter: enterAction, exit: exitAction, once: false, css: false };
      unit.members.push(a);
      triggerUnits.add(unit);
      // Tripped already (the timeline is in the activation range, or has no range to enter, as the
      // document timeline): the animation plays at once; else it waits, paused at its start.
      pushScroll();
      const spec = unit.spec;
      const tripped = spec !== null && spec.timeline !== null && (unit.state === 'active' || triggerWithin(spec, spec.range));
      if (!tripped) pause(a);
      if (tripped && unit.state !== 'active') unit.state = 'active';
      if (tripped) fireTrigger(a, 'enter');
      listenForTriggers();
    }
    getAnimations() {
      const data = brand(triggers, this, 'a TimelineTrigger');
      native.flushPlayback();
      return data.unit.members.filter(a => a.trigger && a.trigger.unit === data.unit).map(a => a.self);
    }
  }
  Object.defineProperty(TimelineTrigger.prototype, Symbol.toStringTag, { value: 'TimelineTrigger', configurable: true });

  const eventTriggers = new WeakMap();
  class EventTrigger {
    constructor(options) {
      if (arguments.length < 1 || !isObject(options)) {
        throw new TypeError("Failed to construct 'EventTrigger': 1 argument required and must be an EventTriggerInit dictionary.");
      }
      if (options.eventType === undefined) {
        throw new TypeError("Failed to construct 'EventTrigger': Failed to read the 'eventType' property from 'EventTriggerInit': Required member is undefined.");
      }
      const eventType = String(options.eventType);
      const eventTarget = options.eventTarget === undefined || options.eventTarget === null ? null : options.eventTarget;
      if (eventTarget !== null && !(eventTarget instanceof ET)) {
        throw new TypeError("Failed to construct 'EventTrigger': Failed to read the 'eventTarget' property from 'EventTriggerInit': The provided value is not of type 'EventTarget'.");
      }
      const unit = { members: [], state: 'idle' };
      const data = { eventType, eventTarget, unit };
      eventTriggers.set(this, data);
      const listenTarget = eventTarget === null ? null : (typeof globalThis !== 'undefined' ? globalThis : eventTarget);
      if (listenTarget !== null) {
        apply(addListener, listenTarget, [eventType, (evt) => {
          if (evt && evt.target === eventTarget) {
            unit.state = 'active';
            for (const a of [...unit.members]) fireTrigger(a, 'enter');
          }
        }, true]);
      }
    }
    get eventType() { return brand(eventTriggers, this, 'an EventTrigger').eventType; }
    get eventTarget() { return brand(eventTriggers, this, 'an EventTrigger').eventTarget; }
    addAnimation(animation, activateBehavior, deactivateBehavior) {
      const data = brand(eventTriggers, this, 'an EventTrigger');
      const a = animations.get(animation);
      if (!a) throw new TypeError("Failed to execute 'addAnimation' on 'EventTrigger': parameter 1 is not of type 'Animation'.");
      if (activateBehavior === undefined) throw new TypeError("Failed to execute 'addAnimation' on 'EventTrigger': 2 arguments required, but only 1 present.");
      const enterAction = triggerActionOf(activateBehavior, 'AnimationAction');
      const exitAction = deactivateBehavior === undefined ? 'none' : triggerActionOf(deactivateBehavior, 'AnimationAction');
      const unit = data.unit;
      if (a.trigger && a.trigger.unit !== unit) {
        throw new DOMEx('The animation is already attached to another trigger.', 'NotSupportedError');
      }
      if (a.trigger) {
        a.trigger.enter = enterAction;
        a.trigger.exit = exitAction;
        return;
      }
      a.trigger = { unit, enter: enterAction, exit: exitAction, once: false, css: false };
      unit.members.push(a);
    }
    removeAnimation(animation) {
      const data = brand(eventTriggers, this, 'an EventTrigger');
      const a = animations.get(animation);
      if (!a) throw new TypeError("Failed to execute 'removeAnimation' on 'EventTrigger': parameter 1 is not of type 'Animation'.");
      if (a.trigger && a.trigger.unit === data.unit) {
        a.trigger = null;
        const idx = data.unit.members.indexOf(a);
        if (idx >= 0) data.unit.members.splice(idx, 1);
      }
    }
    getAnimations() {
      const data = brand(eventTriggers, this, 'an EventTrigger');
      native.flushPlayback();
      return data.unit.members.filter(a => a.trigger && a.trigger.unit === data.unit).map(a => a.self);
    }
  }
  Object.defineProperty(EventTrigger.prototype, Symbol.toStringTag, { value: 'EventTrigger', configurable: true });

  // A frame of the engine's (animation_frame.rs, `FRAME_MS`).
  const FRAME_MS = 16;
  // The engine's runs now ([id, target, transition, name, start, delay,
  // duration, iterations, direction, fill, easing, held, pseudo]); those it dropped
  // (canceled) leave the list.
  function cssSync(runs) {
    const seen = new Set();
    for (const [index, run] of runs.entries()) {
      seen.add(run[0]);
      const known = cssRuns.get(run[0]);
      if (known !== undefined) {
        animations.get(known).cssListOrder = index;
        cssFollow(known, run);
        continue;
      }
      // One run that cannot be made is left out; the others are listed.
      try {
        const object = cssRun(run);
        animations.get(object).cssListOrder = index;
        cssRuns.set(run[0], object);
      } catch {}
    }
    for (const [id, object] of cssRuns) {
      if (seen.has(id)) continue;
      cssRuns.delete(id);
      live.delete(object);
      // (A run the style dropped no longer waits for its trigger.)
      const gone = animations.get(object);
      if (gone) {
        gone.cssOwner = null;
        gone.cssFreePending = true;
        unbindTrigger(gone);
        if (endedWhilePending(gone)) finishEndedCss(gone);
        else if (gone.css === CSS_ANIMATION || playStateOf(gone) !== 'finished') cancel(gone);
      }
    }
    if (triggerUnits.size > 0) evaluateTriggers();
  }
  // A transition the engine dropped at its end (its time passed: the engine's clock is this one)
  // while its object still waited for its pending play (a busy task, then a style change event
  // before that play's task): it ended, so it finishes, as in Chrome, and is not canceled.
  function endedWhilePending(a) {
    return a.css === CSS_TRANSITION && a.pending === 'play' && !a.scripted && a.cssEnd !== undefined && now() >= a.cssEnd;
  }
  function finishEndedCss(a) {
    cancelPending(a);
    a.startTime = a.cssStart;
    a.holdTime = null;
    settle(a.ready, a.self, false);
    updateFinished(a, true, false);
  }

  function viewRuns(target, entries) {
    const objects = new Map();
    // The CSS animation events (CSS Animations 2 § 4.2) a run's object owes since they were last asked
    // for, as [type, name, elapsed seconds, pseudo]: `animationstart` once its active phase is reached,
    // `animationend` once its after phase is (a run that skips the active phase owes both, in this
    // order). The engine sends events for elements' animations; these runs have none of its.
    const owed = [];
    function owe(a) {
      if (!a.effect || playStateOf(a) === 'idle') return;
      const c = computedTimingOf(a.effect);
      if (c.phase === 'none') return;
      const name = a.viewName, pseudo = a.viewPseudo;
      if (c.phase !== 'before' && !a.viewStarted) {
        a.viewStarted = true;
        owed.push(['animationstart', name, Math.max(Math.min(-timingOn(a.effect).delay, c.active), 0) / 1000, pseudo]);
      }
      if (c.phase === 'after' && !a.viewEnded) {
        a.viewEnded = true;
        owed.push(['animationend', name, c.active / 1000, pseudo]);
      }
    }
    // A run that started and did not end is canceled with its object.
    function cancelRun(a) {
      if (a.viewStarted && !a.viewEnded && a.effect) {
        a.viewEnded = true;
        const c = computedTimingOf(a.effect);
        owed.push(['animationcancel', a.viewName, (c.activeTime === null ? 0 : c.activeTime) / 1000, a.viewPseudo]);
      }
      cancel(a);
    }
    function sync(entries) {
      const seen = new Set();
      for (const [box, index, pseudo, name, delay, duration, iterations, direction, fill, easing, paused] of entries) {
        const key = `${box}:${index}:${name}`;
        seen.add(key);
        const existing = objects.get(key);
        const state = existing && animations.get(existing);
        const time = now();
        const held = paused ? (state && currentTimeOf(state)) ?? 0 : null;
        const start = state ? state.startTime ?? (time - (state.holdTime ?? 0)) : time;
        const run = [null, target, false, name, start, delay, duration, iterations, direction, fill, easing, held, pseudo, null, null];
        if (existing) {
          if (playStateOf(state) !== 'idle') cssFollow(existing, run);
        } else {
          const object = cssRun(run);
          animations.get(object).viewRun = true;
          animations.get(object).viewSlot = [box, index];
          animations.get(object).viewName = name;
          animations.get(object).viewPseudo = pseudo;
          objects.set(key, object);
        }
      }
      for (const [key, object] of objects) {
        if (!seen.has(key)) { cancelRun(animations.get(object)); objects.delete(key); }
      }
    }
    sync(entries);
    return {
      sync,
      events() {
        for (const object of objects.values()) owe(animations.get(object));
        return owed.splice(0, owed.length);
      },
      sample() {
        const values = [];
        for (const object of objects.values()) {
          const a = animations.get(object);
          if (!a.effect || playStateOf(a) === 'idle') continue;
          const progress = computedTimingOf(a.effect).directed;
          if (progress !== undefined) values.push(a.viewSlot[0], a.viewSlot[1], progress);
        }
        return values;
      },
      scripted() {
        const out = [];
        const list = [];
        for (const o of live) {
          const a = animations.get(o);
          if (!a || a.viewRun || !a.effect || a.effect.target !== target) continue;
          const pseudo = a.effect.pseudo;
          if (typeof pseudo !== 'string' || !pseudo.startsWith('::view-transition')) continue;
          if (playStateOf(a) === 'idle') continue;
          list.push(a);
        }
        list.sort((x, y) => x.seq - y.seq);
        for (const a of list) {
          let progress = computedTimingOf(a.effect).directed;
          if (progress === undefined && a.pending === 'play') {
            const t = timingOn(a.effect);
            if (t.delay <= 0 || t.fill === 'backwards' || t.fill === 'both') progress = 0;
          }
          if (progress === undefined) continue;
          const frames = a.effect.object ? a.effect.object.getKeyframes() : [];
          if (!frames || frames.length === 0) continue;
          const props = new Set();
          for (const f of frames) {
            for (const k of Object.keys(f)) {
              if (k !== 'offset' && k !== 'computedOffset' && k !== 'easing' && k !== 'composite') props.add(k);
            }
          }
          let css = '';
          for (const prop of props) {
            const keyframes = frames.filter(f => f[prop] !== undefined);
            if (keyframes.length === 0) continue;
            let lo = keyframes[0], hi = keyframes[keyframes.length - 1];
            for (let i = 0; i < keyframes.length; i++) {
              const off = keyframes[i].computedOffset;
              if (off <= progress) lo = keyframes[i];
              if (off >= progress) { hi = keyframes[i]; break; }
            }
            const cssProp = prop.startsWith('--') ? prop : prop.replace(/[A-Z]/g, m => '-' + m.toLowerCase());
            let val = lo[prop];
            if (lo !== hi && hi.computedOffset > lo.computedOffset) {
              const t = (progress - lo.computedOffset) / (hi.computedOffset - lo.computedOffset);
              const n0 = Number(lo[prop]), n1 = Number(hi[prop]);
              if (cssProp === 'opacity' && Number.isFinite(n0) && Number.isFinite(n1)) {
                val = String(n0 + (n1 - n0) * t);
              } else if (t >= 0.5) {
                val = hi[prop];
              }
            }
            css += `${cssProp}:${val};`;
          }
          if (css) out.push(a.effect.pseudo, css);
        }
        return out;
      },
      active() {
        for (const object of objects.values()) {
          const state = playStateOf(animations.get(object));
          if (state !== 'finished' && state !== 'idle') return true;
        }
        for (const o of live) {
          const a = animations.get(o);
          if (!a || a.viewRun || !a.effect || a.effect.target !== target) continue;
          const pseudo = a.effect.pseudo;
          if (typeof pseudo !== 'string' || !pseudo.startsWith('::view-transition')) continue;
          const state = playStateOf(a);
          if (state !== 'finished' && state !== 'idle') return true;
        }
        return false;
      },
      release() {
        for (const object of objects.values()) cancelRun(animations.get(object));
        objects.clear();
        return owed.splice(0, owed.length);
      },
    };
  }
  // An object script does not control follows its run's play state
  // (`animation-play-state` paused or running again).
  // pyro: and the CSS properties script did not override follow their CSS values, script
  // controlled or not (CSS Animations 2 § 4.2): `animation-timeline` (and range), the timing
  // properties, `animation-play-state`.
  function cssFollow(object, run) {
    const a = animations.get(object);
    if (a.css !== CSS_ANIMATION) return cssFollowPlayState(a, run);
    const ov = a.overrides || new Set();
    const [, target, , , , delay, duration, iterations, direction, fill, , held, pseudo, timelineText, trigger, , , composition] = run;
    // A new `animation-trigger` or timeline trigger (its text, or the element declaring it: the
    // trigger's timeline follows that element) binds the run to it anew; none, or a run that
    // became scroll-driven (no trigger applies to it), unbinds it.
    const wanted = trigger && !timelineText ? trigger : null;
    // (A trigger script attached the animation to stays: only CSS's binding follows its style.)
    const cssBound = !!a.trigger && a.trigger.css;
    const bound = wanted
      ? cssBound && a.triggerKey === JSON.stringify([wanted[0], wanted[2]]) && a.triggerSource === wanted[1]
      : !cssBound;
    if (!bound && !a.triggerCancelled) {
      if (wanted) {
        armTrigger(a, wanted, null, false);
      } else if (cssBound) {
        unbindTrigger(a);
        a.triggerKey = null;
        a.triggerSource = null;
        if (a.overrides) a.overrides.delete('playState');
        play(a, false);
      }
    }
    // A triggered CSS animation follows `animation-play-state` too: paused holds a running one
    // (and its trigger's playing actions wait), running again goes on (CSS Animations 2 § triggers).
    if (wanted && a.trigger && a.trigger.css) {
      const paused = !!wanted[3];
      if (paused !== a.trigger.cssPaused) {
        a.trigger.cssPaused = paused;
        if (paused) {
          if (playStateOf(a) === 'running') { pause(a); a.trigger.pausedByCss = true; }
        } else {
          const wasPaused = a.trigger.pausedByCss;
          a.trigger.pausedByCss = false;
          // (Its trigger tripped while the style held it: it plays now.)
          if (wasPaused || (a.trigger.unit.state === 'active' && playStateOf(a) === 'paused' && a.holdTime !== -1e-6)) play(a, false);
        }
      }
    }
    const scrollDriven = timelineText !== null && timelineText !== undefined;
    // The timeline (Web Animations 2, "setting the timeline of an animation").
    const key = scrollDriven ? timelineText[0] : null;
    if (key !== a.cssTimelineKey && !ov.has('timeline')) {
      const wasProgress = a.scrollDriven === true;
      a.cssTimelineKey = key;
      if (scrollDriven) {
        if (!ov.has('rangeStart')) { try { a.rangeStart = parseRange(timelineText[1], false, 'rangeStart'); } catch { a.rangeStart = 'normal'; } }
        if (!ov.has('rangeEnd')) { try { a.rangeEnd = parseRange(timelineText[2], true, 'rangeEnd'); } catch { a.rangeEnd = 'normal'; } }
      }
      const next = scrollDriven ? cssTimeline(timelineText[0], target, pseudo) : documentTimeline;
      a.scrollDriven = scrollDriven;
      if (wasProgress || scrollDriven) {
        setTimelineOf(a, next);
        if (next === null && !a.cssPaused && !ov.has('playState')) {
          a.cssTimelineConverted = false;
          if (!a.scripted && !a.cssHeld && a.key !== undefined) reportState(a.key, null);
          if (key === 'none') {
            a.holdTime = 0;
            a.startTime = null;
          } else {
            a.holdTime = null;
            a.startTime = null;
            a.pending = null;
            schedulePending(a, 'play');
            a.autoAlign = true;
            a.unresolvedProgress = null;
          }
        } else if (wasProgress && !scrollDriven && next === documentTimeline && a.startTime !== null) {
          a.cssTimelineConverted = true;
          track(a);
          report(a);
        } else if (next === documentTimeline && a.startTime === null && a.holdTime === null && !a.cssPaused && !ov.has('playState')) {
          a.cssTimelineConverted = false;
          play(a, false);
        } else if (scrollDriven && next !== null && a.cssTimelineConverted) {
          a.cssTimelineConverted = false;
          if (!a.scripted && !a.cssHeld && a.key !== undefined) reportState(a.key, null);
        }
      }
    } else if (scrollDriven && a.scrollDriven) {
      if (key && key.startsWith('--') && !ov.has('timeline')) {
        const next = cssTimeline(key, target, pseudo);
        if (next !== a.timeline) {
          setTimelineOf(a, next);
          if (next === null && !a.cssPaused && !ov.has('playState')) {
            a.holdTime = null;
            a.startTime = null;
            a.pending = null;
            schedulePending(a, 'play');
            a.autoAlign = true;
            a.unresolvedProgress = null;
          }
        }
      }
      // A new `animation-range`.
      let moved = false;
      for (const [k, i, isEnd] of [['rangeStart', 1, false], ['rangeEnd', 2, true]]) {
        if (ov.has(k)) continue;
        let r;
        try { r = parseRange(timelineText[i], isEnd, k); } catch { r = 'normal'; }
        if (JSON.stringify(r) !== JSON.stringify(a[k])) { a[k] = r; moved = true; }
      }
      if (moved) rangeChanged(a);
    }
    // The timing properties.
    if (a.effect && !ov.has('effect')) {
      const want = {
        delay, iterations, direction, fill,
        duration: a.scrollDriven && duration === 0 ? 'auto' : duration,
      };
      let changed = false;
      for (const f of Object.keys(want)) {
        if (ov.has('timing:' + f) || a.effect.timing[f] === want[f]) continue;
        a.effect.timing = { ...a.effect.timing, [f]: want[f] };
        changed = true;
      }
      if (composition && COMPOSITES.includes(composition) && !ov.has('composite') && a.effect.composite !== composition) {
        a.effect.composite = composition;
        changed = true;
      }
      if (changed) timingChanged(a);
    }
    // `animation-play-state`: the engine's run times one CSS controls alone; script's (or a
    // progress-based one) is paused or played.
    if (ov.has('playState')) return;
    if (a.cssOwner && !a.scrollDriven && !a.trigger) {
      const paused = held !== null;
      if (a.cssPaused !== paused) {
        a.cssPaused = paused;
        if (playStateOf(a) !== 'idle') {
          if (paused) pause(a); else play(a, false);
        }
      }
      return;
    }
    // pyro: a view transition's run follows `animation-play-state` once script controls it only
    // when the property changes (CSS Animations 1 § 3): one script finished while paused stays
    // finished, and its transition ends (Chrome; WPT css-view-transitions `scoped/run_in_parallel`).
    if (a.viewRun) {
      const paused = held !== null;
      const changed = a.cssPaused !== paused;
      a.cssPaused = paused;
      if (a.scripted && !a.scrollDriven && !changed) return;
    }
    if (!a.scripted && !a.scrollDriven) return cssFollowPlayState(a, run);
    // A scroll-driven animation script controls follows `animation-play-state` when that changes,
    // not at every style change (one whose timeline script cleared holds its time, and a style change
    // that leaves `running` alone does not play it again).
    if (a.scrollDriven && a.scripted) {
      const pausedNow = held !== null;
      const changedNow = a.cssPaused !== pausedNow;
      a.cssPaused = pausedNow;
      if (!changedNow) return;
    }
    const state = playStateOf(a);
    if (held !== null) {
      if (state !== 'paused' && state !== 'idle' && a.pending !== 'pause') {
        if (a.scrollDriven) {
          a.cssHeld = true;
          if (a.startTime === null && a.holdTime === null) {
            const timelineNow = timelineTime(a.timeline);
            if (timelineNow !== null) {
              const range = rangeOffsets(a) || [0, 100];
              const aligned = a.rate >= 0 ? range[0] : range[1];
              a.holdTime = (timelineNow - aligned) * a.rate;
              a.startTime = null;
              a.pending = null;
              a.autoAlign = false;
              settle(a.ready, a.self, false);
              track(a);
              updateFinished(a, false, false);
              return;
            }
          }
        }
        pause(a);
      }
    } else if (state === 'paused' && a.pending !== 'play') {
      if (a.scrollDriven && a.cssHeld && a.holdTime !== null) {
        const timelineNow = timelineTime(a.timeline);
        if (timelineNow !== null && a.rate !== 0) {
          a.cssHeld = false;
          const range = rangeOffsets(a) || [0, 100];
          a.startTime = a.rate >= 0 ? range[0] : range[1];
          a.holdTime = null;
          a.pending = null;
          a.autoAlign = true;
          if (!a.scripted && !a.cssTimelineConverted && a.key !== undefined) reportState(a.key, null);
          settle(a.ready, a.self, false);
          track(a);
          updateFinished(a, false, false);
          return;
        }
      }
      play(a, false);
    }
  }
  // Web Animations 2, "setting the timeline of an animation" (as CSS sets it: not script's).
  function setTimelineOf(a, next) {
    if (next === a.timeline) return;
    const previous = playStateOf(a);
    const ct = currentTimeOf(a);
    const endBefore = endOf(a);
    const progress = ct === null ? null : endBefore > 0 && endBefore !== Infinity ? ct / endBefore : 0;
    a.timeline = next;
    const toFinite = next !== null && timelineStateOf(next)?.scroll;
    if (toFinite) {
      applyPendingRate(a);
      a.autoAlign = true;
      a.startTime = null;
      a.holdTime = null;
      const savedProgress = a.unresolvedProgress;
      const savedPlayState = a.unresolvedPlayState;
      a.unresolvedProgress = null;
      a.unresolvedPlayState = null;
      const effectivePrevious = previous !== 'idle' ? previous : (savedPlayState ?? previous);
      if (effectivePrevious === 'running' || effectivePrevious === 'finished') {
        if (a.pending === null) a.ready = deferred();
        cancelPending(a);
        schedulePending(a, 'play');
      } else if (effectivePrevious === 'paused') {
        const p = savedProgress !== null && savedProgress !== undefined ? savedProgress : progress;
        if (p !== null) a.holdTime = p * endOf(a);
      }
    } else if (progress !== null) {
      a.unresolvedProgress = next === null ? progress : null;
      a.unresolvedPlayState = next === null ? previous : null;
      a.autoAlign = false;
      a.alignedStart = false;
      if (a.startTime !== null) a.holdTime = null;
      silentlySetCurrentTime(a, progress * endOf(a));
      if (a.pending === 'pause' && next !== null) {
        a.holdTime = progress * endOf(a);
        a.startTime = null;
      }
    } else {
      a.unresolvedProgress = null;
      a.unresolvedPlayState = next === null && previous !== 'idle' ? previous : null;
    }
    track(a);
    updateFinished(a, false, false);
  }
  // A run CSS alone controls: its start or held time from the engine.
  function cssFollowPlayState(a, run) {
    if (a.scripted || a.pending !== null || a.scrollDriven) return;
    const start = run[4], held = run[11];
    if (held !== null) {
      if (a.startTime === null && a.holdTime === held) return;
      a.startTime = null;
      a.holdTime = held;
    } else {
      if (a.holdTime === null && a.startTime === start) return;
      a.startTime = start;
      a.holdTime = null;
    }
    updateFinished(a, true, false);
  }
  Object.defineProperty(CSSAnimation.prototype, Symbol.toStringTag, { value: 'CSSAnimation', configurable: true });
  Object.defineProperty(CSSTransition.prototype, Symbol.toStringTag, { value: 'CSSTransition', configurable: true });

  // ----- Animatable and DocumentOrShadowRoot -------------------------------

  // A new range on a progress-based timeline: an auto-aligned start time follows it.
  function rangeChanged(a) {
    // (A script animation's start time that is still the one the range gave it follows the range.)
    if (progressBased(a) && a.startTime !== null) {
      if (a.holdTime !== null && a.pending === null && timelineTime(a.timeline) !== null) {
        a.holdTime = null;
      }
      if (a.holdTime === null && (!a.scripted || a.alignedStart !== false)) {
        const range = rangeOffsets(a) || [0, 100];
        a.startTime = a.rate >= 0 ? range[0] : range[1];
        a.alignedStart = a.startTime;
      }
      a.previousTime = null;
    }
    updateFinished(a, false, false);
  }

  function animate(target, keyframes, options) {
    const effect = new KeyframeEffect(target, keyframes, options);
    let timeline = target && target.ownerDocument ? target.ownerDocument.timeline : documentTimeline;
    let id = '';
    let rangeStart = 'normal';
    let rangeEnd = 'normal';
    if (isObject(options)) {
      if (options.id !== undefined) id = String(options.id);
      if (options.timeline !== undefined) timeline = options.timeline;
      if (options.rangeStart !== undefined) rangeStart = parseRange(options.rangeStart, false, 'rangeStart');
      if (options.rangeEnd !== undefined) rangeEnd = parseRange(options.rangeEnd, true, 'rangeEnd');
    }
    const animation = new Animation(effect, timeline);
    animations.get(animation).id = id;
    animations.get(animation).rangeStart = rangeStart;
    animations.get(animation).rangeEnd = rangeEnd;
    animation.play();
    return animation;
  }

  const compositeRank = a => a.cssOwner ? a.css : a.viewRun ? 1.5 : 2;
  function compareComposite(x, y) {
    const type = compositeRank(x) - compositeRank(y);
    if (type || !x.cssOwner) return type || x.seq - y.seq;
    if (x.cssOwner !== y.cssOwner) {
      const pos = apply(comparePosition, x.cssOwner, [y.cssOwner]);
      return pos & 1 ? x.seq - y.seq : pos & 4 ? -1 : 1;
    }
    return x.cssPseudoOrder - y.cssPseudoOrder ||
      (x.css === CSS_ANIMATION ? x.cssListOrder - y.cssListOrder :
        (x.cssGeneration - y.cssGeneration) || (x.cssName < y.cssName ? -1 : x.cssName > y.cssName ? 1 : 0) || x.seq - y.seq);
  }
  // In composite order.
  function relevant(filter) {
    const out = [];
    for (const o of [...live]) {
      const a = animations.get(o);
      if (!isRelevant(a)) {
        live.delete(o);
        continue;
      }
      const target = a.effect.target;
      if (target && filter(target, a)) out.push(a);
    }
    // CSS transitions, then CSS animations, then script animations.
    out.sort(compareComposite);
    return out.map(a => a.self);
  }

  function viewPseudoMatch(effectPseudo, filterPseudo, subtree) {
    if (effectPseudo === filterPseudo) return true;
    if (!subtree || !effectPseudo || !filterPseudo) return false;
    if (filterPseudo === '::view-transition') return /^::view-transition/.test(effectPseudo);
    const gm = /^::view-transition-group\(([^)]+)\)$/.exec(filterPseudo);
    if (gm) {
      const name = gm[1];
      return effectPseudo === `::view-transition-image-pair(${name})`
        || effectPseudo === `::view-transition-old(${name})`
        || effectPseudo === `::view-transition-new(${name})`
        || effectPseudo === `::view-transition-group-children(${name})`;
    }
    const pm = /^::view-transition-image-pair\(([^)]+)\)$/.exec(filterPseudo);
    if (pm) {
      const name = pm[1];
      return effectPseudo === `::view-transition-old(${name})`
        || effectPseudo === `::view-transition-new(${name})`;
    }
    return false;
  }

  function elementAnimations(el, options) {
    let subtree = false;
    let pseudo = undefined;
    if (isObject(options)) {
      if (options.subtree !== undefined) subtree = !!options.subtree;
      if (options.pseudoElement !== undefined && options.pseudoElement !== null) {
        pseudo = pseudoElement(options.pseudoElement);
      }
    }
    if (!isConnected(el)) return [];
    return relevant((target, a) => {
      if (pseudo !== undefined) {
        if (!viewPseudoMatch(a.effect.pseudo ?? null, pseudo, subtree)) return false;
        return target === el || (subtree && apply(contains, el, [target]));
      }
      if (target === el) return a.effect.pseudo === null || subtree;
      return subtree && apply(contains, el, [target]);
    });
  }

  function rootAnimations(root) {
    return relevant(target => isConnected(target) && apply(getRootNode, target, []) === root);
  }

  const workletAnimations = new Set();
  class WorkletAnimation extends Animation {
    constructor(animatorName, effectsArg = null, timeline = documentTimeline, options = undefined) {
      if (arguments.length < 1) {
        throw new TypeError("Failed to construct 'WorkletAnimation': 1 argument required, but only 0 present.");
      }
      const name = String(animatorName);
      let effectList;
      if (effectsArg === undefined || effectsArg === null) {
        effectList = [];
      } else if (effects.has(effectsArg)) {
        effectList = [effectsArg];
      } else if (isObject(effectsArg) && typeof effectsArg[Symbol.iterator] === 'function') {
        effectList = Array.from(effectsArg);
        if (effectList.length === 0) {
          throw new DOMException("Failed to construct 'WorkletAnimation': Effects sequence must not be empty.", 'NotSupportedError');
        }
        for (const e of effectList) {
          if (!effects.has(e)) {
            throw new TypeError("Failed to construct 'WorkletAnimation': Element of effects sequence is not of type 'AnimationEffect'.");
          }
        }
      } else {
        throw new TypeError("Failed to construct 'WorkletAnimation': The provided value is not of type 'AnimationEffect'.");
      }
      if (!native.hasWorkletAnimator(name)) {
        throw new DOMException(`Failed to construct 'WorkletAnimation': The animator '${name}' has not been registered.`, 'InvalidStateError');
      }
      super(effectList[0] ?? null, timeline);
      const a = animations.get(this);
      let optionsJson = '';
      if (options !== undefined) {
        try { optionsJson = JSON.stringify(options) ?? ''; } catch { optionsJson = ''; }
      }
      a.isWorklet = true;
      a.workletAnimatorName = name;
      a.workletOptionsJson = optionsJson;
      a.workletEffects = effectList.map(e => effects.get(e));
      a.workletLocalTimes = effectList.map(() => null);
      a.workletInstanceId = 0;
    }
    get animatorName() { return brand(animations, this, 'a WorkletAnimation').workletAnimatorName; }
  }
  Object.defineProperty(WorkletAnimation.prototype, Symbol.toStringTag, { value: 'WorkletAnimation', configurable: true });

  function tickWorkletAnimations() {
    if (workletAnimations.size === 0) return;
    for (const a of [...workletAnimations]) {
      const state = playStateOf(a);
      if (state === 'idle' || a.replaceState === 'removed') {
        workletAnimations.delete(a);
        report(a);
        continue;
      }
      let ct;
      if (progressBased(a)) {
        if (a.pending === 'play' && a.autoAlign && timelineTime(a.timeline) !== null) {
          runPendingPlay(a);
        }
        const rawPct = currentTimeOf(a);
        if (rawPct === null) {
          if (a.workletLocalTimes.some(x => x !== null)) {
            a.workletLocalTimes = a.workletEffects.map(() => null);
            report(a);
          }
          continue;
        }
        const tlSt = timelines.get(a.timeline);
        const t0 = a.workletEffects[0].timing;
        const dur0 = t0.duration === 'auto' ? 0 : t0.duration;
        const act0 = (dur0 === 0 || t0.iterations === 0) ? 0 : dur0 * t0.iterations;
        const end = Math.max(t0.delay + act0 + t0.endDelay, 0);
        const range = (tlSt && tlSt.timeRange != null) ? tlSt.timeRange : (end > 0 && end < Infinity ? end : 1000);
        ct = (rawPct / 100) * range;
      } else {
        ct = currentTimeOf(a);
        if (ct === null) {
          if (a.workletLocalTimes.some(x => x !== null)) {
            a.workletLocalTimes = a.workletEffects.map(() => null);
            report(a);
          }
          continue;
        }
      }
      const timingsJson = JSON.stringify(a.workletEffects.map(e => {
        const t = e.timing;
        return {
          delay: t.delay,
          endDelay: t.endDelay,
          fill: t.fill === 'auto' ? 'none' : t.fill,
          iterationStart: t.iterationStart,
          iterations: t.iterations,
          duration: t.duration,
          direction: t.direction,
          easing: t.easing.text,
        };
      }));
      const res = native.tickWorkletAnimator(a.workletInstanceId, a.workletAnimatorName, a.workletOptionsJson, ct, timingsJson);
      if (res !== null) {
        a.workletInstanceId = res[0];
        a.workletLocalTimes = JSON.parse(res[1]);
        report(a);
      }
    }
  }

  const shadowAnimations = new WeakMap();
  class ShadowAnimation extends Animation {
    constructor(source, newTarget) {
      if (arguments.length < 2) {
        throw new TypeError(`Failed to construct 'ShadowAnimation': 2 arguments required, but only ${arguments.length} present.`);
      }
      if (!animations.has(source)) {
        throw new TypeError("Failed to construct 'ShadowAnimation': parameter 1 is not of type 'Animation'.");
      }
      const isEl = isObject(newTarget) && (typeof Element === 'function' && newTarget instanceof Element);
      const isPseudo = isObject(newTarget) && (typeof CSSPseudoElement === 'function' && newTarget instanceof CSSPseudoElement);
      if (!isEl && !isPseudo) {
        throw new TypeError("Failed to construct 'ShadowAnimation': parameter 2 is not of type '(Element or CSSPseudoElement)'.");
      }
      super();
      shadowAnimations.set(this, { source });
    }
    get sourceAnimation() {
      return brand(shadowAnimations, this, 'a ShadowAnimation').source;
    }
  }
  Object.defineProperty(ShadowAnimation.prototype, Symbol.toStringTag, { value: 'ShadowAnimation', configurable: true });

  // WebIDL: the attributes and operations of an interface are enumerable properties of its prototype.
  for (const C of [Animation, ShadowAnimation, AnimationEffect, KeyframeEffect, AnimationTimeline, DocumentTimeline, AnimationPlaybackEvent,
    ScrollTimeline, ViewTimeline, TimelineTrigger, EventTrigger, CSSAnimation, CSSTransition, WorkletAnimation]) {
    for (const key of Reflect.ownKeys(C.prototype)) {
      if (key === 'constructor' || typeof key === 'symbol') continue;
      const d = Object.getOwnPropertyDescriptor(C.prototype, key);
      if (d && d.configurable && !d.enumerable) Object.defineProperty(C.prototype, key, { enumerable: true });
    }
  }

  return {
    Animation, AnimationEffect, GroupEffect, SequenceEffect, AnimationNodeList, KeyframeEffect, AnimationTimeline, DocumentTimeline, AnimationPlaybackEvent,
    ScrollTimeline, ViewTimeline, TimelineTrigger, EventTrigger,
    CSSAnimation, CSSTransition, ShadowAnimation, WorkletAnimation,
    _groupImpl,
    validateEventAnimation(value, transition) {
      if (animations.get(value)?.css !== (transition ? CSS_TRANSITION : CSS_ANIMATION))
        throw new TypeError(transition ? 'Expected a CSSTransition' : 'Expected a CSSAnimation');
    },
    cssObject: id => cssRuns.get(id) ?? null,
    beforeCssEvent(id, ty) {
      const o = cssRuns.get(id);
      if (!o) return;
      const a = animations.get(o);
      if (!a) return;
      if (a.pending === 'play') {
        runPendingPlay(a, a.cssStart ?? timelineTime(a.timeline));
      }
      if (ty === 'animationend' || ty === 'transitionend') {
        updateFinished(a, true, false);
      }
    },
    timelineInfo: tl => {
      const st = timelines.get(tl);
      return st === undefined ? null : st.scroll ? true : st.origin;
    },
    animate, elementAnimations, rootAnimations, cssSync, viewRuns, flushDueFinished, tickWorkletAnimations, timeline: () => documentTimeline, inactiveTimeline,
  };
})
