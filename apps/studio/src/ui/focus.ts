/*
  Keyboard focus tracking.

  Pyro answers `matches(':focus-visible')` correctly but does not repaint when it changes, so a ring
  styled only with :focus-visible never shows. The kit therefore marks the element that received focus
  from the keyboard with `data-focus-visible`, and the theme styles that attribute (see index.css).
  Installed once, when the kit is first imported.
*/

const ATTR = 'data-focus-visible';
const MODIFIERS = new Set(['Meta', 'Control', 'Alt', 'Shift', 'CapsLock']);

let keyboard = false;
let installed = false;

/** True when the user's last input was a key press, not a pointer press. */
export function lastInputWasKeyboard(): boolean {
  return keyboard;
}

function isTextEntry(el: HTMLElement): boolean {
  if (el.tagName === 'TEXTAREA' || el.isContentEditable) return true;
  if (el.tagName !== 'INPUT') return false;
  const type = (el as HTMLInputElement).type;
  return !['checkbox', 'radio', 'button', 'submit', 'reset', 'range', 'file', 'image'].includes(type);
}

export function installFocusVisible(): void {
  if (installed || typeof document === 'undefined') return;
  installed = true;
  document.addEventListener(
    'keydown',
    (event) => {
      if (!MODIFIERS.has(event.key)) keyboard = true;
    },
    true,
  );
  const onPointer = () => {
    keyboard = false;
  };
  document.addEventListener('pointerdown', onPointer, true);
  document.addEventListener('mousedown', onPointer, true);
  document.addEventListener(
    'focusin',
    (event) => {
      const el = event.target;
      if (el instanceof HTMLElement && (keyboard || isTextEntry(el))) el.setAttribute(ATTR, '');
    },
    true,
  );
  document.addEventListener(
    'focusout',
    (event) => {
      const el = event.target;
      if (el instanceof HTMLElement) el.removeAttribute(ATTR);
    },
    true,
  );
}

const FOCUSABLE =
  'a[href],button:not([disabled]),input:not([disabled]),textarea:not([disabled]),[tabindex]:not([tabindex="-1"])';

/** The elements inside `root` that Tab can reach, in order. */
export function focusables(root: HTMLElement): HTMLElement[] {
  return Array.from(root.querySelectorAll<HTMLElement>(FOCUSABLE)).filter(
    (el) => !el.hasAttribute('data-focus-skip') && el.getAttribute('aria-hidden') !== 'true',
  );
}
