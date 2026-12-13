(native => {
  'use strict';
  const token = Symbol(), children = new WeakMap();
  const cleanup = new FinalizationRegistry(({cache, key, ref}) => {
    const map = cache.deref();
    if (map && map.get(key) === ref) map.delete(key);
  });
  function handle(element, parent, type, argument) {
    const key = argument === null ? type : type + '(' + argument + ')';
    let cache = children.get(parent);
    if (!cache) children.set(parent, cache = new Map());
    const existing = cache.get(key)?.deref();
    if (existing) return existing;
    const object = new CSSPseudoElement(token, element, parent, type, argument, key);
    const ref = new WeakRef(object);
    cache.set(key, ref);
    cleanup.register(object, {cache:new WeakRef(cache), key, ref});
    return object;
  }
  function logicalButton(el, dir) {
    if (dir.includes('-')) return dir;
    const style = getComputedStyle(el), mode = style.writingMode, rtl = style.direction === 'rtl';
    const horizontal = !mode || mode === 'horizontal-tb';
    const blockStart = horizontal ? 'up' : mode.endsWith('-rl') ? 'right' : 'left';
    const inlineStart = horizontal ? (rtl ? 'right' : 'left') :
      (rtl !== (mode === 'sideways-lr') ? 'down' : 'up');
    const opposite = {up:'down', down:'up', left:'right', right:'left'};
    if (dir === blockStart) return 'block-start';
    if (dir === opposite[blockStart]) return 'block-end';
    return dir === inlineStart ? 'inline-start' : 'inline-end';
  }
  function fromElement(element, selector) {
    const parsed = native.parse(selector);
    if (!parsed) return null;
    const [kind, arg] = parsed;
    if (kind === '::scroll-button') return handle(element, element, kind, logicalButton(element, arg));
    let parent = element;
    if (kind.startsWith('::view-transition-')) {
      parent = handle(element, parent, '::view-transition', null);
      if (kind !== '::view-transition-group') parent = handle(element, parent, '::view-transition-group', arg);
      if (kind === '::view-transition-old' || kind === '::view-transition-new')
        parent = handle(element, parent, '::view-transition-image-pair', arg);
    }
    return handle(element, parent, kind, arg);
  }
  let geometryNode;
  class CSSPseudoElement {
    #element; #parent; #type; #argument; #selector;
    static {
      const vt = { '::view-transition': 13, '::view-transition-group': 14, '::view-transition-image-pair': 15, '::view-transition-old': 16, '::view-transition-new': 17 };
      geometryNode = o => {
        if (!(#element in o)) return null;
        let code = 3;
        if (o.#type === '::before') code = 1;
        else if (o.#type === '::after') code = 2;
        else if (o.#type === '::scroll-button') code = 4 + ['block-start', 'inline-start', 'inline-end', 'block-end'].indexOf(o.#argument);
        else if (o.#type === '::marker') code = o.#parent === o.#element ? 8 : o.#parent.#type === '::before' ? 9 : o.#parent.#type === '::after' ? 10 : 3;
        else if (o.#type === '::scroll-marker') code = 11;
        else if (o.#type === '::scroll-marker-group') code = 12;
        else if (o.#type in vt) code = vt[o.#type];
        return [o.#element, code, o.#argument];
      };
    }
    constructor(key, element, parent, type, argument, selector) {
      if (key !== token) throw new TypeError('Illegal constructor');
      this.#element=element; this.#parent=parent; this.#type=type; this.#argument=argument; this.#selector=selector;
    }
    get type() { return this.#type; }
    get element() { return this.#element; }
    get parent() { return this.#parent; }
    get selectorText() { return this.#selector; }
    pseudo(type) {
      if (!(#element in this)) throw new TypeError('Illegal invocation');
      if (arguments.length === 0) throw new TypeError('A pseudo-element selector is required');
      const parsed = native.parse(type);
      if (!parsed) return null;
      const [kind, arg] = parsed, parent = this.#type;
      if ((parent === '::before' || parent === '::after') && kind === '::marker')
        return handle(this.#element, this, kind, arg);
      if (parent === '::view-transition' && kind === '::view-transition-group' ||
          arg === this.#argument && (parent === '::view-transition-group' && kind === '::view-transition-image-pair' ||
          parent === '::view-transition-image-pair' && (kind === '::view-transition-old' || kind === '::view-transition-new')))
        return handle(this.#element, this, kind, arg);
      return null;
    }
    // CSSOM View GeometryUtils.
    getBoxQuads(...options) { return native.geometry('getBoxQuads', this, ...options); }
    convertQuadFromNode(quad, from, ...options) {
      if (arguments.length < 2) throw new TypeError("Failed to execute 'convertQuadFromNode' on 'CSSPseudoElement': 2 arguments required, but only " + arguments.length + ' present.');
      return native.geometry('convertQuadFromNode', this, quad, from, ...options);
    }
    convertRectFromNode(rect, from, ...options) {
      if (arguments.length < 2) throw new TypeError("Failed to execute 'convertRectFromNode' on 'CSSPseudoElement': 2 arguments required, but only " + arguments.length + ' present.');
      return native.geometry('convertRectFromNode', this, rect, from, ...options);
    }
    convertPointFromNode(point, from, ...options) {
      if (arguments.length < 2) throw new TypeError("Failed to execute 'convertPointFromNode' on 'CSSPseudoElement': 2 arguments required, but only " + arguments.length + ' present.');
      return native.geometry('convertPointFromNode', this, point, from, ...options);
    }
  }
  for (const key of ['type','element','parent','selectorText','pseudo','getBoxQuads','convertQuadFromNode','convertRectFromNode','convertPointFromNode'])
    Object.defineProperty(CSSPseudoElement.prototype,key,{enumerable:true});
  Object.defineProperty(CSSPseudoElement.prototype,Symbol.toStringTag,{value:'CSSPseudoElement',configurable:true});
  Object.defineProperty(CSSPseudoElement,'length',{value:0});
  function fromHit(element, type, nestedMarker) {
    if (type.startsWith('::scroll-button(') || type.startsWith('::view-transition')) return fromElement(element, type);
    const object = handle(element, element, type, null);
    return nestedMarker ? handle(element, object, '::marker', null) : object;
  }
  return {CSSPseudoElement,fromElement,fromHit,geometryNode:o => geometryNode(o)};
})
