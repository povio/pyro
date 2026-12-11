import clsx, { type ClassValue } from 'clsx';

/*
  cn(): clsx, plus "the later class wins" for utilities that set the same thing.

  Tailwind orders its CSS by its own rules, not by the order of names in `class`, so
  `cn('border-line', invalid && 'border-bad')` or a caller's `className="w-40"` over a kit default
  would otherwise win or lose by accident. cn() drops the earlier of two classes from the same group
  (same variants, same property), for the groups listed below. Anything it does not know passes
  through untouched.
*/

const TEXT_SIZE = /^(2xs|xs|sm|base|lg|xl|[2-9]xl|\[(\d|\.\d|length:).*\])$/;
const TEXT_OTHER = /^(left|center|right|justify|start|end|wrap|nowrap|balance|pretty|ellipsis|clip|inherit)$/;
const BORDER_WIDTH = /^(0|2|4|8|\[(\d|\.\d|length:).*\])$/;
const BORDER_SIDE = /^[xytrblse](-|$)/;
const BORDER_OTHER = /^(solid|dashed|dotted|double|hidden|none|collapse|separate|spacing-.*)$/;
const FONT_WEIGHT = /^(thin|extralight|light|normal|medium|semibold|bold|extrabold|black|\[\d+\])$/;
const FONT_FAMILY = /^(sans|mono|serif)$/;
const BG_OTHER = /^(none|cover|contain|auto|center|top|bottom|left|right|repeat|no-repeat|fixed|local|scroll|clip-|origin-|blend-|linear-|radial-|conic-|gradient-|size-|position-|\[(url|image:|length:|linear|radial|conic))/;
const ROUNDED = /^(none|xs|sm|md|lg|xl|[2-4]xl|full|\[.*\])$/;
const DISPLAY = new Set(['block', 'inline-block', 'inline', 'flex', 'inline-flex', 'grid', 'inline-grid', 'hidden', 'contents', 'table', 'flow-root']);
const POSITION = new Set(['static', 'fixed', 'absolute', 'relative', 'sticky']);
const FLEX_DIR = new Set(['flex-row', 'flex-col', 'flex-row-reverse', 'flex-col-reverse']);
const FLEX_WRAP = new Set(['flex-wrap', 'flex-nowrap', 'flex-wrap-reverse']);
const FLEX_SIZE = /^flex-(1|auto|none|initial|\[.*\])$/;
const SIMPLE = ['min-w', 'max-w', 'min-h', 'max-h', 'gap-x', 'gap-y', 'gap', 'overflow-x', 'overflow-y', 'overflow', 'opacity', 'cursor', 'z', 'leading', 'tracking', 'whitespace', 'select', 'pointer-events', 'justify-items', 'justify-self', 'justify', 'items', 'self', 'content', 'w', 'h', 'size', 'top', 'right', 'bottom', 'left'];
const SPACING = /^-?(p|m)([xytrblse]?)-/;
/* A wider group clears the narrower ones set before it: p-2 after px-4 removes px-4. */
const CLEARS: Record<string, string[]> = {
  p: ['px', 'py', 'pt', 'pr', 'pb', 'pl', 'ps', 'pe'],
  px: ['pl', 'pr', 'ps', 'pe'],
  py: ['pt', 'pb'],
  m: ['mx', 'my', 'mt', 'mr', 'mb', 'ml', 'ms', 'me'],
  mx: ['ml', 'mr', 'ms', 'me'],
  my: ['mt', 'mb'],
  size: ['w', 'h'],
  overflow: ['overflow-x', 'overflow-y'],
  gap: ['gap-x', 'gap-y'],
};

function groupOf(utility: string): string | null {
  if (DISPLAY.has(utility)) return 'display';
  if (POSITION.has(utility)) return 'position';
  if (FLEX_DIR.has(utility)) return 'flex-dir';
  if (FLEX_WRAP.has(utility)) return 'flex-wrap';
  if (FLEX_SIZE.test(utility)) return 'flex';
  if (utility === 'shrink' || utility.startsWith('shrink-')) return 'shrink';
  if (utility === 'grow' || utility.startsWith('grow-')) return 'grow';
  if (utility === 'shadow' || utility.startsWith('shadow-')) return 'shadow';
  if (utility.startsWith('text-')) {
    const rest = utility.slice(5);
    if (TEXT_SIZE.test(rest)) return 'text-size';
    if (TEXT_OTHER.test(rest)) return null;
    return 'text-color';
  }
  if (utility.startsWith('bg-')) return BG_OTHER.test(utility.slice(3)) ? null : 'bg';
  if (utility === 'border') return 'border-width';
  if (utility.startsWith('border-')) {
    const rest = utility.slice(7);
    if (BORDER_WIDTH.test(rest)) return 'border-width';
    if (BORDER_SIDE.test(rest) || BORDER_OTHER.test(rest)) return null;
    return 'border-color';
  }
  if (utility === 'rounded') return 'rounded';
  if (utility.startsWith('rounded-')) return ROUNDED.test(utility.slice(8)) ? 'rounded' : null;
  if (utility.startsWith('font-')) {
    const rest = utility.slice(5);
    if (FONT_WEIGHT.test(rest)) return 'font-weight';
    if (FONT_FAMILY.test(rest)) return 'font-family';
    return null;
  }
  const spacing = SPACING.exec(utility);
  if (spacing) return spacing[1] + spacing[2];
  for (const prefix of SIMPLE) {
    if (utility.startsWith(prefix + '-') || utility.startsWith('-' + prefix + '-')) return prefix;
  }
  return null;
}

/** Split "hover:dark:bg-x!" into its variants ("hover:dark:") and utility ("bg-x"), minding brackets. */
function split(name: string): [string, string] {
  let depth = 0;
  let cut = 0;
  for (let i = 0; i < name.length; i++) {
    const c = name[i];
    if (c === '[' || c === '(') depth++;
    else if (c === ']' || c === ')') depth--;
    else if (c === ':' && depth === 0) cut = i + 1;
  }
  let utility = name.slice(cut);
  if (utility.endsWith('!')) utility = utility.slice(0, -1);
  else if (utility.startsWith('!')) utility = utility.slice(1);
  return [name.slice(0, cut), utility];
}

const cache = new Map<string, string>();

function merge(input: string): string {
  const hit = cache.get(input);
  if (hit !== undefined) return hit;
  const names = input.split(/\s+/).filter(Boolean);
  const keys: (string | null)[] = [];
  const last = new Map<string, number>();
  const drop = new Set<number>();
  names.forEach((name, index) => {
    const [variants, utility] = split(name);
    const group = groupOf(utility);
    if (!group) {
      keys.push(null);
      return;
    }
    const key = variants + group;
    keys.push(key);
    const previous = last.get(key);
    if (previous !== undefined) drop.add(previous);
    last.set(key, index);
    for (const narrower of CLEARS[group] ?? []) {
      const at = last.get(variants + narrower);
      if (at !== undefined) {
        drop.add(at);
        last.delete(variants + narrower);
      }
    }
  });
  const out = drop.size === 0 ? names.join(' ') : names.filter((_, index) => !drop.has(index)).join(' ');
  if (cache.size > 4000) cache.clear();
  cache.set(input, out);
  return out;
}

/**
 * Join class names (strings, arrays, objects, falsy values: as clsx). When two Tailwind utilities set
 * the same thing, the later one wins, so a `className` passed to a kit component overrides its defaults.
 */
export function cn(...inputs: ClassValue[]): string {
  return merge(clsx(inputs));
}
