// Picture-in-Picture for video elements (https://w3c.github.io/picture-in-picture/) for one realm:
// PictureInPictureWindow, PictureInPictureEvent, and the algorithms behind HTMLVideoElement.requestPictureInPicture()
// and Document.exitPictureInPicture() (pip.rs defines the members that call them). A headless browser opens no
// floating window; what a page observes is real: the document's Picture-in-Picture element (`pictureInPictureElement`,
// `:picture-in-picture`, kept natively), the window object with the video's size (0 once it is left), and the
// enter/leave events with their ordering. `native` gives what is not per object:
//   info(video)          [readyState, hasVideoTrack, videoWidth, videoHeight]
//   policy(video)        the document's permissions policy allows picture-in-picture (reports a violation when not)
//   activation(video)    the video's window has transient activation;  consume(video) spends it
//   flag(video, on)      sets or clears the `:picture-in-picture` state and the document's element
//   fire(target, event)  dispatches a trusted event
//   postTask(fn)         runs fn in a task of the document's event loop
// and, for Document Picture-in-Picture (a popup of this document, pip.rs / popup.rs `open_document_pip`):
//   topLevel()           this window is a top-level one that is not a Picture-in-Picture window itself
//   pageActivation()     this window has transient activation;  pageConsume() spends it
//   open(width, height)  the WindowProxy of a new Picture-in-Picture window (0: the browser's size)
(function (native) {
  'use strict';
  const token = Symbol('pyro');
  const O = Object;
  const PromiseC = Promise, TypeErrorC = TypeError, DOMExceptionC = DOMException;
  const apply = Reflect.apply, define = O.defineProperty, get = O.getOwnPropertyDescriptor;
  const EventC = Event, EventTargetC = EventTarget;
  const addListener = EventTargetC.prototype.addEventListener;
  const removeListener = EventTargetC.prototype.removeEventListener;
  const hasAttribute = Element.prototype.hasAttribute;

  const dom = (message, name) => new DOMExceptionC(message, name);
  const illegal = name => new TypeErrorC(`Failed to construct '${name}': Illegal constructor`);
  const invocation = (what, cls) => new TypeErrorC(`Failed to execute '${what}' on '${cls}': Illegal invocation`);
  const disabled = video => apply(hasAttribute, video, ['disablepictureinpicture']);

  // The window of each Picture-in-Picture session: its size is the video's while it lasts, 0 afterwards.
  const windows = new WeakMap();
  const need = (self, what) => {
    const st = windows.get(self);
    if (st === undefined) throw invocation(what, 'PictureInPictureWindow');
    return st;
  };

  class PictureInPictureWindow extends EventTargetC {
    constructor(t) {
      if (t !== token) throw illegal('PictureInPictureWindow');
      super();
      windows.set(this, { width: 0, height: 0 });
    }
    get width() { return need(this, 'width').width; }
    get height() { return need(this, 'height').height; }
  }

  // `onresize`, as the handler attribute of an EventTarget made here.
  {
    const handlers = new WeakMap();
    define(PictureInPictureWindow.prototype, 'onresize', {
      enumerable: true, configurable: true,
      get() { need(this, 'onresize'); return handlers.get(this)?.value ?? null; },
      set(v) {
        need(this, 'onresize');
        const old = handlers.get(this);
        if (typeof v !== 'function' && !(v !== null && typeof v === 'object')) {
          if (old) { apply(removeListener, this, ['resize', old.fn]); handlers.delete(this); }
        } else if (old) old.value = v;
        else {
          const entry = { value: v, fn: e => (typeof entry.value === 'function' ? apply(entry.value, this, [e]) : undefined) };
          handlers.set(this, entry);
          apply(addListener, this, ['resize', entry.fn]);
        }
      },
    });
  }

  const eventWindows = new WeakMap();
  class PictureInPictureEvent extends EventC {
    constructor(type, init) {
      if (arguments.length < 2) {
        throw new TypeErrorC(`Failed to construct 'PictureInPictureEvent': 2 arguments required, but only ${arguments.length} present.`);
      }
      super(type, init);
      // `pictureInPictureWindow` is a required member of the dictionary.
      const win = init === null || init === undefined ? undefined : init.pictureInPictureWindow;
      if (!windows.has(win)) {
        throw new TypeErrorC("Failed to construct 'PictureInPictureEvent': Failed to read the 'pictureInPictureWindow' property from 'PictureInPictureEventInit': Required member is undefined or is not of type 'PictureInPictureWindow'.");
      }
      eventWindows.set(this, win);
    }
    get pictureInPictureWindow() {
      const win = eventWindows.get(this);
      if (win === undefined) throw invocation('pictureInPictureWindow', 'PictureInPictureEvent');
      return win;
    }
  }

  // The document's session: the element in Picture-in-Picture, its window, and the `resize` listener that
  // follows the video's size.
  let current = null;

  function fire(target, event) { native.fire(target, event); }

  // "Enter Picture-in-Picture": the element becomes the document's, the window gets the video's size, and
  // `enterpictureinpicture` bubbles from the video.
  function enter(video) {
    const [, , width, height] = native.info(video);
    const win = new PictureInPictureWindow(token);
    const size = windows.get(win);
    size.width = width;
    size.height = height;
    const entry = {
      video, win,
      // The video's own `resize` is the size the window follows (the window is the video's picture).
      onresize() {
        if (current !== entry) return;
        const [, , w, h] = native.info(video);
        if (w === size.width && h === size.height) return;
        size.width = w;
        size.height = h;
        fire(win, new EventC('resize'));
      },
    };
    native.flag(video, true);
    current = entry;
    apply(addListener, video, ['resize', entry.onresize]);
    fire(video, new PictureInPictureEvent('enterpictureinpicture', { bubbles: true, pictureInPictureWindow: win }));
  }

  // "Exit Picture-in-Picture", the part a page can see: the document has no element (so a `leavepictureinpicture`
  // handler already reads null), the window is 0 by 0, and the event bubbles from the video that left.
  function leave() {
    const entry = current;
    if (entry === null) return;
    current = null;
    native.flag(entry.video, false);
    apply(removeListener, entry.video, ['resize', entry.onresize]);
    const size = windows.get(entry.win);
    size.width = 0;
    size.height = 0;
    fire(entry.video, new PictureInPictureEvent('leavepictureinpicture', { bubbles: true, pictureInPictureWindow: entry.win }));
  }

  // HTMLVideoElement.requestPictureInPicture().
  function request(video) {
    try {
      // The policy first (a SecurityError, and the violation report), then the element's own state.
      if (!native.policy(video)) throw dom('Picture-in-Picture is disabled by permissions policy.', 'SecurityError');
      const [ready, hasVideo] = native.info(video);
      if (ready === 0) throw dom('Metadata for the video element are not loaded yet.', 'InvalidStateError');
      if (!hasVideo) throw dom('The video element has no video track.', 'InvalidStateError');
      if (disabled(video)) throw dom('Picture-in-Picture is disabled for this video element.', 'InvalidStateError');
      if (current === null) {
        // Only a first request needs a user gesture, and it spends it: the same activation cannot also
        // start fullscreen, or another video's request.
        if (!native.activation(video)) {
          throw dom('Must be handling a user gesture if there isn\'t already an element in Picture-in-Picture.', 'NotAllowedError');
        }
        native.consume(video);
      } else if (current.video === video) {
        // Already there: the same window, no event.
        return PromiseC.resolve(current.win);
      }
      return new PromiseC((resolve, fail) => native.postTask(() => {
        try {
          // The attribute may have been set while the request was pending.
          if (disabled(video)) throw dom('Picture-in-Picture is disabled for this video element.', 'InvalidStateError');
          if (current !== null && current.video === video) { resolve(current.win); return; }
          // The element already in Picture-in-Picture leaves first, in this same task and before the new
          // one is the document's element.
          leave();
          enter(video);
          resolve(current.win);
        } catch (e) { fail(e); }
      }));
    } catch (e) {
      return PromiseC.reject(e);
    }
  }

  // Document.exitPictureInPicture(): `main` is false for a document with no browsing context.
  function exit(main) {
    try {
      if (!main || current === null) throw dom('There is no Picture-in-Picture element in this document.', 'InvalidStateError');
      const entry = current;
      return new PromiseC((resolve, fail) => native.postTask(() => {
        try {
          if (current === entry) leave();
          resolve();
        } catch (e) { fail(e); }
      }));
    } catch (e) {
      return PromiseC.reject(e);
    }
  }

  // The `disablepictureinpicture` attribute of the video in Picture-in-Picture was set: it leaves.
  function attributeChanged(video) {
    const entry = current;
    if (entry === null || entry.video !== video || !disabled(video)) return;
    native.postTask(() => { if (current === entry) leave(); });
  }

  // ---- Document Picture-in-Picture ------------------------------------------------------------------
  const events = new WeakMap();
  class DocumentPictureInPictureEvent extends EventC {
    constructor(type, init) {
      if (arguments.length < 2) {
        throw new TypeErrorC(`Failed to construct 'DocumentPictureInPictureEvent': 2 arguments required, but only ${arguments.length} present.`);
      }
      super(type, init);
      const win = init === null || init === undefined ? undefined : init.window;
      if (win === null || (typeof win !== 'object' && typeof win !== 'function')) {
        throw new TypeErrorC("Failed to construct 'DocumentPictureInPictureEvent': Failed to read the 'window' property from 'DocumentPictureInPictureEventInit': Required member is undefined or is not of type 'Window'.");
      }
      events.set(this, win);
    }
    get window() {
      if (!events.has(this)) throw invocation('window', 'DocumentPictureInPictureEvent');
      return events.get(this);
    }
  }

  // [EnforceRange] unsigned long long.
  function enforceRange(value, member) {
    const n = +value;
    if (!Number.isFinite(n)) throw new TypeErrorC(`Failed to execute 'requestWindow' on 'DocumentPictureInPicture': Failed to read the '${member}' property from 'DocumentPictureInPictureOptions': Value is ${n}, which is not a finite number.`);
    const t = Math.trunc(n);
    if (t < 0 || t > 9007199254740991) throw new TypeErrorC(`Failed to execute 'requestWindow' on 'DocumentPictureInPicture': Failed to read the '${member}' property from 'DocumentPictureInPictureOptions': Value is outside the 'unsigned long long' value range.`);
    return t;
  }

  // The document's one Picture-in-Picture window, while it is open: its `closed` is the opener's view of it.
  const session = { window: null };
  const stale = () => {
    const w = session.window;
    if (w === null) return;
    let closed = true;
    try { closed = w.closed; } catch (e) { /* gone */ }
    if (closed) session.window = null;
  };
  const dpip = new WeakMap();
  class DocumentPictureInPicture extends EventTargetC {
    constructor(t) {
      if (t !== token) throw illegal('DocumentPictureInPicture');
      super();
      dpip.set(this, true);
    }
    get window() {
      if (!dpip.has(this)) throw invocation('window', 'DocumentPictureInPicture');
      stale();
      return session.window;
    }
    requestWindow(options) {
      try {
        if (!dpip.has(this)) throw invocation('requestWindow', 'DocumentPictureInPicture');
        // The dictionary's members are read in lexicographic order.
        let width, height;
        if (options !== undefined && options !== null) {
          if (typeof options !== 'object' && typeof options !== 'function') {
            throw new TypeErrorC("Failed to execute 'requestWindow' on 'DocumentPictureInPicture': The provided value is not of type 'DocumentPictureInPictureOptions'.");
          }
          void options.disallowReturnToOpener;
          if (options.height !== undefined) height = enforceRange(options.height, 'height');
          void options.preferInitialWindowPlacement;
          if (options.width !== undefined) width = enforceRange(options.width, 'width');
        }
        // Only a top-level window asks, and not a Picture-in-Picture window.
        if (!native.topLevel()) {
          throw dom('A Picture-in-Picture window can only be opened from a top-level window.', 'NotAllowedError');
        }
        if ((width === undefined) !== (height === undefined)) {
          throw new RangeError("Failed to execute 'requestWindow' on 'DocumentPictureInPicture': Both width and height must be specified.");
        }
        if (!native.pageActivation()) {
          throw dom('Document Picture-in-Picture requires user activation.', 'NotAllowedError');
        }
        // One window at a time: the open one closes.
        stale();
        if (session.window !== null) {
          try { session.window.close(); } catch (e) { /* already gone */ }
          session.window = null;
        }
        const win = native.open(width === undefined ? 0 : width, height === undefined ? 0 : height);
        native.pageConsume();
        session.window = win;
        const self = this;
        // `enter` is a task of its own, after the promise's reactions (WPT returns-window-with-document
        // "requestWindow timing").
        native.postTask(() => {
          fire(self, new DocumentPictureInPictureEvent('enter', { window: win }));
        });
        return PromiseC.resolve(win);
      } catch (e) {
        return PromiseC.reject(e);
      }
    }
  }
  {
    const handlers = new WeakMap();
    define(DocumentPictureInPicture.prototype, 'onenter', {
      enumerable: true, configurable: true,
      get() { if (!dpip.has(this)) throw invocation('onenter', 'DocumentPictureInPicture'); return handlers.get(this)?.value ?? null; },
      set(v) {
        if (!dpip.has(this)) throw invocation('onenter', 'DocumentPictureInPicture');
        const old = handlers.get(this);
        if (typeof v !== 'function' && !(v !== null && typeof v === 'object')) {
          if (old) { apply(removeListener, this, ['enter', old.fn]); handlers.delete(this); }
        } else if (old) old.value = v;
        else {
          const entry = { value: v, fn: e => (typeof entry.value === 'function' ? apply(entry.value, this, [e]) : undefined) };
          handlers.set(this, entry);
          apply(addListener, this, ['enter', entry.fn]);
        }
      },
    });
  }
  const documentPictureInPicture = new DocumentPictureInPicture(token);

  for (const C of [PictureInPictureWindow, PictureInPictureEvent, DocumentPictureInPicture, DocumentPictureInPictureEvent]) {
    define(C.prototype, Symbol.toStringTag, { value: C.name, configurable: true });
    for (const k of O.getOwnPropertyNames(C.prototype)) {
      if (k === 'constructor') continue;
      const d = get(C.prototype, k);
      d.enumerable = true;
      define(C.prototype, k, d);
    }
  }
  define(PictureInPictureWindow, 'length', { value: 0, configurable: true });
  define(PictureInPictureEvent, 'length', { value: 2, configurable: true });
  define(DocumentPictureInPicture, 'length', { value: 0, configurable: true });
  define(DocumentPictureInPictureEvent, 'length', { value: 2, configurable: true });

  return {
    PictureInPictureWindow, PictureInPictureEvent, DocumentPictureInPicture, DocumentPictureInPictureEvent,
    documentPictureInPicture, request, exit, attributeChanged,
  };
});
