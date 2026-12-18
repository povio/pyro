/**
 * Browser-side helper script installed via `addInitScript` / `Profile.initScripts`.
 * Must remain 100% self-contained ES2022 JS with zero external closure references.
 */

function installPyroAudit(): void {
  const g = window as any;
  if (g.__pyroAudit) return;

  const problems: string[] = [];
  const announcements: string[] = [];
  const trackedListeners = new WeakMap<EventTarget, Set<string>>();
  const CLICK_EVENTS = new Set([
    'click',
    'mousedown',
    'pointerdown',
    'mouseup',
    'pointerup',
    'keydown',
    'keyup',
  ]);

  // 1. Track native addEventListener/removeEventListener before app scripts run.
  const origAdd = EventTarget.prototype.addEventListener;
  const origRemove = EventTarget.prototype.removeEventListener;
  EventTarget.prototype.addEventListener = function (
    type: string,
    listener: EventListenerOrEventListenerObject | null,
    options?: boolean | AddEventListenerOptions,
  ) {
    if (listener && CLICK_EVENTS.has(type) && this instanceof Element) {
      let set = trackedListeners.get(this);
      if (!set) {
        set = new Set();
        trackedListeners.set(this, set);
      }
      set.add(type);
    }
    return origAdd.call(this, type, listener, options);
  };
  EventTarget.prototype.removeEventListener = function (
    type: string,
    listener: EventListenerOrEventListenerObject | null,
    options?: boolean | EventListenerOptions,
  ) {
    if (CLICK_EVENTS.has(type) && this instanceof Element) {
      const set = trackedListeners.get(this);
      if (set) set.delete(type);
    }
    return origRemove.call(this, type, listener, options);
  };

  // 2. Capture console.error + uncaught errors + unhandled rejections.
  const formatArg = (v: unknown): string => {
    if (v instanceof Error) return v.message || String(v);
    if (typeof v === 'string') return v;
    try {
      return JSON.stringify(v);
    } catch {
      return String(v);
    }
  };
  const origConsoleError = console.error.bind(console);
  console.error = (...args: unknown[]) => {
    problems.push(`console.error: ${args.map(formatArg).join(' ').slice(0, 300)}`);
    return origConsoleError(...args);
  };
  window.addEventListener('error', (ev: ErrorEvent) => {
    const msg = ev.error instanceof Error ? ev.error.message : ev.message || 'Uncaught error';
    problems.push(`runtime error: ${String(msg).slice(0, 300)}`);
  });
  window.addEventListener('unhandledrejection', (ev: PromiseRejectionEvent) => {
    problems.push(`unhandled rejection: ${formatArg(ev.reason).slice(0, 300)}`);
  });

  // 3. Observe aria-live / status / alert announcements.
  let liveObserverStarted = false;
  const seenLive = new Set<string>();
  const recordLiveNode = (node: Element) => {
    const text = (node.textContent ?? '').replace(/\s+/g, ' ').trim();
    if (!text) return;
    const role = node.getAttribute('role') ?? '';
    const live = node.getAttribute('aria-live') ?? (role === 'alert' ? 'assertive' : role === 'status' || role === 'log' ? 'polite' : '');
    if (!live || live === 'off') return;
    const entry = `[${live}${role ? `/${role}` : ''}] ${text.slice(0, 200)}`;
    if (!seenLive.has(entry)) {
      seenLive.add(entry);
      announcements.push(entry);
    }
  };
  const ensureLiveObserver = () => {
    if (liveObserverStarted || !document.documentElement) return;
    liveObserverStarted = true;
    const obs = new MutationObserver((mutations) => {
      for (const m of mutations) {
        const target = m.target instanceof Element ? m.target : m.target.parentElement;
        const liveEl = target?.closest('[aria-live], [role="status"], [role="alert"], [role="log"]');
        if (liveEl) recordLiveNode(liveEl);
        for (const added of Array.from(m.addedNodes)) {
          if (added instanceof Element) {
            if (added.matches('[aria-live], [role="status"], [role="alert"], [role="log"]')) {
              recordLiveNode(added);
            }
            for (const sub of Array.from(added.querySelectorAll('[aria-live], [role="status"], [role="alert"], [role="log"]'))) {
              recordLiveNode(sub);
            }
          }
        }
      }
    });
    obs.observe(document.documentElement, { childList: true, subtree: true, characterData: true });
  };
  if (document.readyState !== 'loading') ensureLiveObserver();
  else document.addEventListener('DOMContentLoaded', ensureLiveObserver, { once: true });

  const isVisible = (el: Element): boolean => {
    if (!(el instanceof HTMLElement) && !(el instanceof SVGElement)) return false;
    const rects = el.getClientRects();
    if (rects.length === 0) return false;
    const style = getComputedStyle(el);
    if (style.display === 'none' || style.visibility === 'hidden' || Number(style.opacity) === 0) return false;
    const box = el.getBoundingClientRect();
    return box.width > 0 && box.height > 0;
  };
  const textOf = (el: Element | null | undefined): string =>
    (el?.textContent ?? '').replace(/\s+/g, ' ').trim();
  const quote = (value: string) => `"${value.length > 40 ? `${value.slice(0, 40)}…` : value}"`;

  const cssPath = (el: Element): string => {
    if (el.id) {
      try {
        if (document.querySelectorAll(`#${CSS.escape(el.id)}`).length === 1) {
          return `#${CSS.escape(el.id)}`;
        }
      } catch {}
    }
    const parts: string[] = [];
    let cur: Element | null = el;
    while (cur && cur.nodeType === 1 && cur !== document.documentElement) {
      let part = cur.tagName.toLowerCase();
      if (cur.id) {
        part += `#${CSS.escape(cur.id)}`;
        parts.unshift(part);
        break;
      }
      const parent: Element | null = cur.parentElement;
      if (parent) {
        const siblings = Array.from(parent.children).filter((c) => c.tagName === cur!.tagName);
        if (siblings.length > 1) {
          part += `:nth-of-type(${siblings.indexOf(cur) + 1})`;
        }
      }
      parts.unshift(part);
      cur = parent;
    }
    return parts.join(' > ') || el.tagName.toLowerCase();
  };

  const dialogs = () => Array.from(document.querySelectorAll('[role="dialog"], [role="alertdialog"]')).filter(isVisible);
  const topDialog = () => dialogs().at(-1);

  // 4. Layout measurement (generalized from tiny-template smoke-page.ts).
  function measureLayout(opts?: { ignoreSelectors?: string[]; appRootSelector?: string; requireHeading?: boolean }) {
    const faults: string[] = [];
    const ignoreList = ['#tanstack_devtools', '[data-live-announcer]', '[aria-hidden="true"]', ...(opts?.ignoreSelectors ?? [])];
    const ignoreSel = ignoreList.join(', ');
    const inApp = (el: Element) => {
      try {
        return !ignoreSel || el.closest(ignoreSel) === null;
      } catch {
        return true;
      }
    };
    const dialog = topDialog();
    const scope =
      dialog ??
      (opts?.appRootSelector ? document.querySelector(opts.appRootSelector) : null) ??
      document.querySelector('#app, #root, main') ??
      document.body;
    if (!scope) return faults;

    const viewportW = document.documentElement.clientWidth;
    const isWide = viewportW >= 1024;

    let pageTableScrolls = false;
    for (const table of Array.from(scope.querySelectorAll('table'))) {
      if (!isVisible(table) || !inApp(table)) continue;
      let box = table.parentElement;
      while (box && box !== document.body && getComputedStyle(box).overflowX === 'visible') box = box.parentElement;
      const ownBox = box && box !== document.body ? box : null;
      const rect = table.getBoundingClientRect();
      const edge = ownBox ? ownBox.getBoundingClientRect().left + ownBox.clientWidth : viewportW - window.scrollX;
      if (rect.right <= edge + 1) continue;

      const headers = Array.from(table.querySelectorAll('thead th'));
      const hidden = headers.findIndex((header) => header.getBoundingClientRect().right > edge + 1);
      const title = hidden < 0 ? '' : textOf(headers[hidden]);
      const from =
        hidden < 0
          ? 'its last columns are'
          : hidden === headers.length - 1
            ? `the last column (${title ? quote(title) : 'the row buttons'}) is`
            : `the columns from ${title ? quote(title) : `column ${hidden + 1}`} on are`;
      const size = `${Math.round(rect.width)} px wide with room for ${Math.round(edge - rect.left)} px`;
      const overflow = ownBox ? getComputedStyle(ownBox).overflowX : 'auto';
      if (overflow === 'hidden' || overflow === 'clip') {
        faults.push(
          `a table is cut off (${size}) and cannot be scrolled: ${from} out of reach. Use CardTable or InfiniteListPage`,
        );
      } else if (isWide) {
        faults.push(
          `a table needs sideways scrolling (${size}): ${from} off screen. Narrow or drop columns and lower the table's min-w to their sum`,
        );
      } else if (!ownBox) {
        pageTableScrolls = true;
      }
    }

    const cut: Element[] = [];
    for (const el of Array.from(scope.querySelectorAll('*'))) {
      if (el.clientWidth < 8 || el.scrollWidth <= el.clientWidth + 1 || !isVisible(el)) continue;
      const isPicked = el.matches('input[role="combobox"]');
      if (isPicked && el.scrollWidth < el.clientWidth + 6) continue;
      if (el.matches('input, textarea') && !isPicked) continue;
      const style = getComputedStyle(el);
      if (!isPicked) {
        if (style.overflowX !== 'hidden' && style.overflowX !== 'clip') continue;
        if (style.textOverflow !== 'ellipsis' && style.whiteSpace !== 'nowrap') continue;
      }
      const text = isPicked ? (el as HTMLInputElement).value : textOf(el);
      if (!text || !inApp(el) || el.closest('tbody td') || cut.some((other) => other.contains(el))) continue;
      cut.push(el);
      const kind = el.closest('h1, h2, h3, h4, h5, h6')
        ? 'heading'
        : el.closest('th')
          ? 'column header'
          : isPicked || el.closest('[data-type="select-trigger"]')
            ? 'picked option of a Select'
            : el.closest('button, a, [role="tab"]')
              ? 'button or link'
              : el.closest('label')
                ? 'label'
                : 'text';
      faults.push(`${quote(text)} is cut off (${kind}, ${el.clientWidth} px for ${el.scrollWidth} px of text)`);
    }

    if (dialog) {
      if (dialog.scrollWidth > dialog.clientWidth + 1) {
        faults.push(
          `the dialog's content is wider than the dialog (${dialog.scrollWidth} px in ${dialog.clientWidth} px)`,
        );
      }
      return faults;
    }

    const pageWidth = document.documentElement.scrollWidth;
    if (pageWidth > viewportW + 1 && !pageTableScrolls && !faults.some((fault) => fault.startsWith('a table'))) {
      const culprit = Array.from(scope.querySelectorAll('*')).find(
        (el) =>
          isVisible(el) &&
          inApp(el) &&
          el.getBoundingClientRect().right + window.scrollX > viewportW + 1 &&
          !Array.from(el.children).some((child) => child.getBoundingClientRect().right + window.scrollX > viewportW + 1),
      );
      const what = culprit
        ? `: ${textOf(culprit) ? quote(textOf(culprit)) : `<${culprit.tagName.toLowerCase()}>`} sticks out`
        : '';
      faults.push(`the page scrolls sideways (${pageWidth} px of content)${what}`);
    }

    const requireHeading = opts?.requireHeading ?? true;
    if (requireHeading && !Array.from(document.querySelectorAll('h1')).some((h) => isVisible(h) && textOf(h))) {
      faults.push('the page has no heading (an h1 with text)');
    }
    return faults;
  }

  // 5. Native + framework click/key listener inspection.
  function getFrameworkHandlers(el: Element): { click: boolean; key: boolean } {
    let click = false;
    let key = false;
    const anyEl = el as any;
    if (typeof anyEl.onclick === 'function' || typeof anyEl.onmousedown === 'function' || typeof anyEl.onpointerdown === 'function') {
      click = true;
    }
    if (typeof anyEl.onkeydown === 'function' || typeof anyEl.onkeyup === 'function') {
      key = true;
    }
    if (el.hasAttribute('onclick') || el.hasAttribute('onmousedown') || el.hasAttribute('onpointerdown')) {
      click = true;
    }
    if (el.hasAttribute('onkeydown') || el.hasAttribute('onkeyup')) {
      key = true;
    }
    const tracked = trackedListeners.get(el);
    if (tracked) {
      if (tracked.has('click') || tracked.has('mousedown') || tracked.has('pointerdown') || tracked.has('mouseup') || tracked.has('pointerup')) {
        click = true;
      }
      if (tracked.has('keydown') || tracked.has('keyup')) {
        key = true;
      }
    }
    for (const propKey of Object.keys(anyEl)) {
      if (propKey.startsWith('__reactProps$') || propKey.startsWith('__reactEventHandlers$')) {
        const props = anyEl[propKey];
        if (props && typeof props === 'object') {
          if (typeof props.onClick === 'function' || typeof props.onMouseDown === 'function' || typeof props.onPointerDown === 'function') {
            click = true;
          }
          if (typeof props.onKeyDown === 'function' || typeof props.onKeyUp === 'function') {
            key = true;
          }
        }
      }
    }
    if (anyEl._vei && typeof anyEl._vei === 'object') {
      if (anyEl._vei.onClick || anyEl._vei.onMousedown || anyEl._vei.onPointerdown) click = true;
      if (anyEl._vei.onKeydown || anyEl._vei.onKeyup) key = true;
    }
    if (typeof anyEl.$$click === 'function' || typeof anyEl.$$mousedown === 'function' || typeof anyEl.$$pointerdown === 'function') {
      click = true;
    }
    return { click, key };
  }

  const NATIVE_INTERACTIVE_SELECTOR =
    'a[href], button, input:not([type="hidden"]), select, textarea, summary, [role="button"], [role="link"], [role="tab"], [role="menuitem"], [role="menuitemcheckbox"], [role="menuitemradio"], [role="option"], [role="switch"], [role="checkbox"], [role="radio"], [role="combobox"], [role="treeitem"], [tabindex]';
  const SEMANTIC_ROLES = new Set([
    'button',
    'link',
    'tab',
    'menuitem',
    'menuitemcheckbox',
    'menuitemradio',
    'option',
    'switch',
    'checkbox',
    'radio',
    'combobox',
    'treeitem',
    'textbox',
    'searchbox',
    'spinbutton',
    'slider',
  ]);
  const SEMANTIC_TAGS = new Set(['a', 'button', 'input', 'select', 'textarea', 'summary']);

  function isDisabledEl(el: Element): boolean {
    return (
      el.hasAttribute('disabled') ||
      el.getAttribute('aria-disabled') === 'true' ||
      (el as HTMLButtonElement).disabled === true
    );
  }

  function isFocusableEl(el: Element): boolean {
    if (isDisabledEl(el)) return false;
    const tag = el.tagName.toLowerCase();
    const tabIdxAttr = el.getAttribute('tabindex');
    if (tabIdxAttr !== null) {
      const n = Number(tabIdxAttr);
      return Number.isFinite(n) && n >= 0;
    }
    if (tag === 'a') return el.hasAttribute('href');
    return tag === 'button' || tag === 'input' || tag === 'select' || tag === 'textarea' || tag === 'summary';
  }

  function accessibleNameGuess(el: Element): string {
    const ariaLabel = el.getAttribute('aria-label');
    if (ariaLabel && ariaLabel.trim()) return ariaLabel.trim();
    const labelledBy = el.getAttribute('aria-labelledby');
    if (labelledBy) {
      const parts = labelledBy
        .split(/\s+/)
        .map((id) => textOf(document.getElementById(id)))
        .filter(Boolean);
      if (parts.length) return parts.join(' ');
    }
    const text = textOf(el);
    if (text) return text;
    const imgAlt = el.querySelector('img[alt]')?.getAttribute('alt');
    if (imgAlt && imgAlt.trim()) return imgAlt.trim();
    const title = el.getAttribute('title');
    if (title && title.trim()) return title.trim();
    return '';
  }

  function discoverInteractives(opts?: { maxRepeatedSiblings?: number; destructiveRegexSource?: string }) {
    const maxSiblings = opts?.maxRepeatedSiblings ?? 2;
    const destructiveRe = new RegExp(
      opts?.destructiveRegexSource ??
        '\\b(delete|remove|destroy|log\\s*out|sign\\s*out|revoke|cancel\\s+subscription|unsubscribe|purge|reset\\s+all)\\b',
      'i',
    );
    const raw: Element[] = [];
    const seen = new Set<Element>();
    const siblingBucket = new Map<string, number>();

    const all = Array.from(document.querySelectorAll('*'));
    for (const el of all) {
      if (seen.has(el)) continue;
      if (!isVisible(el)) continue;
      const tag = el.tagName.toLowerCase();
      if (tag === 'html' || tag === 'body' || tag === 'script' || tag === 'style' || tag === 'svg' || tag === 'path') {
        continue;
      }
      const style = getComputedStyle(el);
      if (style.pointerEvents === 'none') continue;
      const handlers = getFrameworkHandlers(el);
      const isNativeOrAria = el.matches(NATIVE_INTERACTIVE_SELECTOR);
      const isPointer = style.cursor === 'pointer';

      if (!isNativeOrAria && !handlers.click && !isPointer) continue;

      if (
        !isNativeOrAria &&
        !handlers.click &&
        (tag === 'g' ||
          tag === 'circle' ||
          tag === 'rect' ||
          tag === 'line' ||
          tag === 'polyline' ||
          tag === 'polygon' ||
          tag === 'use' ||
          tag === 'defs' ||
          tag === 'clippath')
      ) {
        continue;
      }

      // Skip SPA root containers (where React/frameworks attach delegated listeners) and layout shells containing <main>.
      if (!isNativeOrAria && (el.id === 'app' || el.id === 'root' || el.id === '__next' || Boolean(el.querySelector('main')))) {
        continue;
      }

      // Skip non-semantic form field wrappers (e.g. React Aria TextField groups with cursor: text that focus inner inputs on click).
      if (!isNativeOrAria && style.cursor === 'text' && Boolean(el.querySelector('input, textarea, select'))) {
        continue;
      }

      // Skip non-semantic children inside an already interactive control (e.g., <img> or <span> inside <a href> or <button>).
      if (
        !isNativeOrAria &&
        !handlers.click &&
        el.parentElement?.closest('a[href], button, [role="button"], [role="link"], [role="tab"], [role="menuitem"]')
      ) {
        continue;
      }

      // Avoid picking children that merely inherit cursor: pointer from a clickable ancestor without their own handler/semantics.
      if (isPointer && !isNativeOrAria && !handlers.click) {
        const ancestor = el.parentElement?.closest('*');
        if (ancestor && seen.has(ancestor) && getComputedStyle(ancestor).cursor === 'pointer') {
          continue;
        }
      }

      // Skip huge container wrappers (e.g. body/main/section with click handler) when they contain smaller interactive controls unless they have explicit role/handler.
      const rect = el.getBoundingClientRect();
      if (!isNativeOrAria && !handlers.click && rect.width > window.innerWidth * 0.9 && rect.height > window.innerHeight * 0.8) {
        continue;
      }

      // Deduplicate repeated siblings (e.g., 50 identical table rows / cards).
      const parent = el.parentElement;
      if (parent) {
        const cls = typeof el.className === 'string' ? el.className.split(/\s+/).slice(0, 3).join('.') : '';
        const bucketKey = `${cssPath(parent)}::${tag}.${cls}`;
        const count = (siblingBucket.get(bucketKey) ?? 0) + 1;
        siblingBucket.set(bucketKey, count);
        if (count > maxSiblings && !el.closest('nav, header, [role="tablist"], [role="menubar"]')) {
          continue;
        }
      }

      seen.add(el);
      raw.push(el);
    }

    return raw.map((el, index) => {
      const tag = el.tagName.toLowerCase();
      const roleAttr = (el.getAttribute('role') ?? '').toLowerCase();
      const style = getComputedStyle(el);
      const handlers = getFrameworkHandlers(el);
      const hasSemanticRole =
        (tag === 'a' ? el.hasAttribute('href') : SEMANTIC_TAGS.has(tag)) || SEMANTIC_ROLES.has(roleAttr);
      const name = accessibleNameGuess(el);
      const text = textOf(el).slice(0, 120);
      const href = tag === 'a' ? (el as HTMLAnchorElement).getAttribute('href') ?? undefined : undefined;
      const rect = el.getBoundingClientRect();
      const isDestructive = destructiveRe.test(`${name} ${text} ${el.getAttribute('aria-label') ?? ''} ${href ?? ''}`);

      return {
        index,
        selector: cssPath(el),
        tag,
        role: roleAttr || (tag === 'a' && el.hasAttribute('href') ? 'link' : SEMANTIC_TAGS.has(tag) ? tag : 'generic'),
        name: name.slice(0, 120),
        cursor: style.cursor,
        hasClickHandler: handlers.click,
        hasKeyHandler: handlers.key,
        hasSemanticRole,
        focusable: isFocusableEl(el),
        disabled: isDisabledEl(el),
        text,
        href,
        isDestructive,
        rect: {
          x: Math.round(rect.x),
          y: Math.round(rect.y),
          width: Math.round(rect.width),
          height: Math.round(rect.height),
        },
      };
    });
  }

  // 6. UI state snapshot & diff (detects both ARIA and non-ARIA overlays/panels/URL changes).
  function collectOverlays() {
    const out: Array<{
      selector: string;
      role: string;
      tag: string;
      isAriaOverlay: boolean;
      textPreview: string;
      width: number;
      height: number;
    }> = [];
    const seen = new Set<Element>();
    for (const el of Array.from(document.querySelectorAll('*'))) {
      if (!isVisible(el)) continue;
      const role = (el.getAttribute('role') ?? '').toLowerCase();
      const isAriaOverlay =
        role === 'dialog' ||
        role === 'alertdialog' ||
        role === 'menu' ||
        role === 'listbox' ||
        role === 'tooltip' ||
        el.tagName.toLowerCase() === 'dialog';
      const style = getComputedStyle(el);
      const rect = el.getBoundingClientRect();
      const z = Number(style.zIndex);
      const isPositionedOverlay =
        (style.position === 'fixed' || (style.position === 'absolute' && Number.isFinite(z) && z >= 10)) &&
        rect.width >= 60 &&
        rect.height >= 30 &&
        el.tagName.toLowerCase() !== 'header' &&
        el.tagName.toLowerCase() !== 'nav';
      if (!isAriaOverlay && !isPositionedOverlay) continue;
      if ([...seen].some((p) => p.contains(el))) continue;
      seen.add(el);
      out.push({
        selector: cssPath(el),
        role: role || 'generic',
        tag: el.tagName.toLowerCase(),
        isAriaOverlay,
        textPreview: textOf(el).slice(0, 120),
        width: Math.round(rect.width),
        height: Math.round(rect.height),
      });
    }
    return out;
  }

  function snapshotUiState() {
    const visibleEls = Array.from(document.querySelectorAll('*')).filter(isVisible);
    const active = document.activeElement && document.activeElement !== document.body ? cssPath(document.activeElement) : 'body';
    const heading = textOf(document.querySelector('h1, h2')).slice(0, 100);
    const bodyText = textOf(document.body);
    return {
      url: location.href,
      pathname: location.pathname,
      search: location.search,
      hash: location.hash,
      heading,
      activeSelector: active,
      visibleCount: visibleEls.length,
      overlays: collectOverlays(),
      textFingerprint: `${bodyText.length}:${bodyText.slice(0, 200)}:${bodyText.slice(-200)}`,
    };
  }

  function diffUiState(before: ReturnType<typeof snapshotUiState>) {
    const after = snapshotUiState();
    const beforeSel = new Set(before.overlays.map((o) => o.selector));
    const afterSel = new Set(after.overlays.map((o) => o.selector));
    const newOverlays = after.overlays.filter((o) => !beforeSel.has(o.selector));
    const closedOverlays = before.overlays.filter((o) => !afterSel.has(o.selector));
    const urlChanged = before.url !== after.url;
    const headingChanged = before.heading !== after.heading;
    const focusChanged = before.activeSelector !== after.activeSelector;
    const domChanged =
      before.textFingerprint !== after.textFingerprint ||
      Math.abs(before.visibleCount - after.visibleCount) > 0 ||
      newOverlays.length > 0 ||
      closedOverlays.length > 0;
    const changed = urlChanged || headingChanged || domChanged || focusChanged;
    const stateLabel = urlChanged
      ? `route:${after.pathname}${after.search}`
      : newOverlays.length > 0
        ? `overlay:${newOverlays[0].textPreview || newOverlays[0].selector}`
        : domChanged
          ? `state:${after.heading || 'dom-update'}`
          : undefined;
    return {
      changed,
      urlChanged,
      fromUrl: before.url,
      toUrl: after.url,
      headingChanged,
      focusChanged,
      domChanged,
      newOverlays,
      closedOverlays,
      stateLabel,
      after,
    };
  }

  // 7. SEO, Best Practices, DOM/Perf diagnostics (Lighthouse-lite).
  function collectPageDiagnostics() {
    const title = textOf(document.querySelector('title'));
    const metaDesc = document.querySelector('meta[name="description"]')?.getAttribute('content')?.trim() ?? '';
    const canonical = document.querySelector('link[rel="canonical"]')?.getAttribute('href')?.trim() ?? '';
    const robots = document.querySelector('meta[name="robots"]')?.getAttribute('content')?.trim() ?? '';
    const htmlLang = document.documentElement.getAttribute('lang')?.trim() ?? '';
    const viewportMeta = document.querySelector('meta[name="viewport"]')?.getAttribute('content')?.trim() ?? '';
    const hasDoctype = document.doctype !== null;
    const charset = document.characterSet || '';

    const genericLinkWords = new Set(['click here', 'here', 'read more', 'more', 'learn more', 'link']);
    const badLinks: Array<{ selector: string; text: string }> = [];
    for (const a of Array.from(document.querySelectorAll('a[href]'))) {
      if (!isVisible(a)) continue;
      const t = accessibleNameGuess(a).toLowerCase();
      if (genericLinkWords.has(t)) {
        badLinks.push({ selector: cssPath(a), text: t });
      }
    }

    const images: Array<{
      selector: string;
      src: string;
      missingAlt: boolean;
      missingDimensions: boolean;
      oversized: boolean;
      distorted: boolean;
      naturalWidth: number;
      naturalHeight: number;
      renderedWidth: number;
      renderedHeight: number;
    }> = [];
    for (const img of Array.from(document.querySelectorAll('img'))) {
      if (!isVisible(img)) continue;
      const rect = img.getBoundingClientRect();
      const missingAlt = !img.hasAttribute('alt');
      const missingDimensions = !img.hasAttribute('width') || !img.hasAttribute('height');
      const nw = img.naturalWidth;
      const nh = img.naturalHeight;
      const rw = Math.round(rect.width);
      const rh = Math.round(rect.height);
      const srcAttr = img.getAttribute('src') ?? '';
      const isSvg = /\.svg(?:[?#]|$)/i.test(srcAttr) || /^data:image\/svg\+xml/i.test(srcAttr);
      const oversized = !isSvg && nw > 0 && rw > 0 && nw > rw * 2.5 && nw - rw > 150;
      const natRatio = nw > 0 && nh > 0 ? nw / nh : 0;
      const renRatio = rw > 0 && rh > 0 ? rw / rh : 0;
      const distorted = natRatio > 0 && renRatio > 0 && Math.abs(natRatio - renRatio) / Math.max(natRatio, renRatio) > 0.25;
      images.push({
        selector: cssPath(img),
        src: (img.getAttribute('src') ?? '').slice(0, 120),
        missingAlt,
        missingDimensions,
        oversized,
        distorted,
        naturalWidth: nw,
        naturalHeight: nh,
        renderedWidth: rw,
        renderedHeight: rh,
      });
    }

    const smallTapTargets: Array<{ selector: string; width: number; height: number }> = [];
    if (document.documentElement.clientWidth <= 480) {
      for (const el of Array.from(document.querySelectorAll('a[href], button, input:not([type="hidden"]), select'))) {
        if (!isVisible(el)) continue;
        const rect = el.getBoundingClientRect();
        if (rect.width > 0 && rect.height > 0 && (rect.width < 24 || rect.height < 24)) {
          smallTapTargets.push({ selector: cssPath(el), width: Math.round(rect.width), height: Math.round(rect.height) });
        }
      }
    }

    const head = document.head;
    const renderBlockingScripts = head
      ? Array.from(head.querySelectorAll('script[src]:not([async]):not([defer]):not([type="module"])')).map(
          (s) => s.getAttribute('src') ?? '',
        )
      : [];

    let maxDepth = 0;
    let totalNodes = 0;
    const walkDepth = (node: Element, depth: number) => {
      totalNodes++;
      if (depth > maxDepth) maxDepth = depth;
      for (const child of Array.from(node.children)) walkDepth(child, depth + 1);
    };
    if (document.documentElement) walkDepth(document.documentElement, 1);

    return {
      title,
      metaDesc,
      canonical,
      robots,
      htmlLang,
      viewportMeta,
      hasDoctype,
      charset,
      badLinks: badLinks.slice(0, 10),
      images: images.slice(0, 20),
      smallTapTargets: smallTapTargets.slice(0, 10),
      renderBlockingScripts,
      domNodes: totalNodes,
      maxDomDepth: maxDepth,
      isHttps: location.protocol === 'https:',
      mixedContentUrls:
        location.protocol === 'https:'
          ? Array.from(document.querySelectorAll('[src^="http://"], link[href^="http://"]')).map((e) =>
              (e.getAttribute('src') ?? e.getAttribute('href') ?? '').slice(0, 120),
            )
          : [],
    };
  }

  function collectSameOriginLinks(): string[] {
    const links = new Set<string>();
    for (const a of Array.from(document.querySelectorAll('a[href]'))) {
      const raw = a.getAttribute('href');
      if (!raw || raw.startsWith('#') || raw.startsWith('mailto:') || raw.startsWith('tel:') || raw.startsWith('javascript:')) {
        continue;
      }
      try {
        const u = new URL(raw, location.href);
        if (u.origin === location.origin) {
          links.add(`${u.pathname}${u.search}`);
        }
      } catch {}
    }
    return [...links];
  }

  function inspectFocusStyle(el: Element | null) {
    if (!el || el === document.body || el === document.documentElement) {
      return { selector: 'body', hasFocusIndicator: false, outline: 'none', boxShadow: 'none' };
    }
    const s = getComputedStyle(el);
    const hasOutline = s.outlineStyle !== 'none' && parseFloat(s.outlineWidth) > 0;
    const hasShadow = s.boxShadow !== 'none' && s.boxShadow !== '';
    return {
      selector: cssPath(el),
      hasFocusIndicator: hasOutline || hasShadow,
      outline: `${s.outlineWidth} ${s.outlineStyle} ${s.outlineColor}`,
      boxShadow: s.boxShadow,
      tag: el.tagName.toLowerCase(),
      text: textOf(el).slice(0, 60),
    };
  }

  g.__pyroAudit = {
    drainProblems: () => problems.splice(0),
    drainAnnouncements: () => announcements.splice(0),
    measureLayout,
    discoverInteractives,
    snapshotUiState,
    diffUiState,
    collectPageDiagnostics,
    collectSameOriginLinks,
    inspectActiveElement: () => inspectFocusStyle(document.activeElement),
    clickSelector: (selector: string) => {
      const el = document.querySelector(selector) as Element | null;
      if (!el) return false;
      el.scrollIntoView({ block: 'center', inline: 'center' });
      if (typeof (el as any).click === 'function') {
        (el as any).click();
      } else {
        el.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true, view: window }));
      }
      return true;
    },
    isVisibleSelector: (selector: string) => {
      const el = document.querySelector(selector);
      return el ? isVisible(el) : false;
    },
  };
}

export const AUDIT_INIT_SCRIPT = `(${installPyroAudit.toString()})()`;

/**
 * Actionable pixel-delta hints for layout faults (ported from tiny-template smoke-page.ts).
 */
export function layoutHints(faults: string[]): string[] {
  const cutOff = (kind: string) =>
    faults
      .map((problem) => new RegExp(`is cut off \\(${kind}, (\\d+) px for (\\d+) px of text\\)`).exec(problem))
      .filter((match): match is RegExpExecArray => match !== null)
      .map((match) => ({ has: Number(match[1]), needs: Number(match[2]) }));

  const hints: string[] = [];
  const headers = cutOff('column header');
  if (headers.length > 0) {
    const missing = Math.max(...headers.map((header) => header.needs - header.has));
    const which =
      headers.length === 1
        ? `widen that column by at least ${missing} px`
        : `widen each cut-off column by at least the px its header is short (the largest is short ${missing} px)`;
    hints.push(
      `next: ${which} in the table columns definition, balance widths across columns, and match min-width to their sum`,
    );
  }

  const selects = cutOff('picked option of a Select');
  if (selects.length > 0) {
    const tightest = selects.reduce((a, b) => (a.has <= b.has ? a : b));
    hints.push(
      `next: the Select has ${tightest.has} px for ${tightest.needs} px of text; give the row fewer columns or put the Select on its own row`,
    );
  }
  return hints;
}
