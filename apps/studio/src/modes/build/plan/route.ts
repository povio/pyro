/**
 * Placing a generated diagram (the sitemap, a user flow): cards in layers and the lines between
 * them. Pure geometry, no React; every number is in the diagram's own pixels.
 *
 * Layers go by distance from the entry cards; a layer is a row ('down') or a column ('right').
 *  - A link to the next layer is a curve through the gap between the two layers.
 *  - A link inside a layer is an arc in front of that layer.
 *  - Every other link (back to an earlier layer, or past one) goes round the outside on a track
 *    of its own, and reaches a card that is not at the edge through the gap beside its layer.
 * So a line may cross another line, but it never runs behind a card.
 */

export type Pt = [number, number];
export interface LinkIn {
  from: string;
  to: string;
  label: string;
  isNew?: boolean;
}
export interface PlacedLink {
  key: string;
  from: string;
  to: string;
  /** The line and its arrow head, as SVG paths. */
  d: string;
  head: string;
  /** The middle of its label. */
  lx: number;
  ly: number;
  label: string;
  isNew?: boolean;
  /** To an earlier layer. */
  back: boolean;
  /** True for a curve (pts are then the four points of one cubic), false for straight runs. */
  curve: boolean;
  pts: Pt[];
}
export interface Placed<N> {
  nodes: (N & { x: number; y: number })[];
  edges: PlacedLink[];
  width: number;
  height: number;
}
export interface PlaceOptions {
  dir: 'down' | 'right';
  /** The size of a card. */
  w: number;
  h: number;
  /** The gap between layers, and between the cards of a layer. */
  main: number;
  cross: number;
  /** Where people come in: the first layer. */
  entry: string[];
  /** Room kept free past the far side of the cards (notes under them) before a track may run there. */
  clear?: number;
}

/** The end of an arrow at (x, y) pointing along `angle` (radians), as an SVG path. */
export function arrowHead(x: number, y: number, angle: number, size = 8): string {
  const a = angle + Math.PI;
  const p = (da: number) => `${(x + Math.cos(a + da) * size).toFixed(1)} ${(y + Math.sin(a + da) * size).toFixed(1)}`;
  return `M ${x.toFixed(1)} ${y.toFixed(1)} L ${p(0.42)} L ${p(-0.42)} Z`;
}

const n1 = (n: number): number => Math.round(n * 10) / 10;
/** A line through the points, with its corners rounded. */
export function roundedPath(pts: Pt[], r = 9): string {
  let d = `M ${n1(pts[0]![0])} ${n1(pts[0]![1])}`;
  for (let i = 1; i < pts.length - 1; i++) {
    const [px, py] = pts[i - 1]!;
    const [x, y] = pts[i]!;
    const [nx, ny] = pts[i + 1]!;
    const a = Math.hypot(x - px, y - py);
    const b = Math.hypot(nx - x, ny - y);
    const k = Math.min(r, a / 2, b / 2);
    if (k < 1) d += ` L ${n1(x)} ${n1(y)}`;
    else d += ` L ${n1(x - ((x - px) / a) * k)} ${n1(y - ((y - py) / a) * k)} Q ${n1(x)} ${n1(y)} ${n1(x + ((nx - x) / b) * k)} ${n1(y + ((ny - y) / b) * k)}`;
  }
  const end = pts[pts.length - 1]!;
  return `${d} L ${n1(end[0])} ${n1(end[1])}`;
}
/** About how wide a label is drawn: 12px text in a pill that is cut at 190px. */
export const labelWidth = (text: string): number => Math.min(190, Math.round(text.length * 6.3) + 18);
/** A point of a cubic curve. */
export const cubicAt = (p: Pt[], u: number): Pt => {
  const v = 1 - u;
  const f = (i: 0 | 1) => v ** 3 * p[0]![i] + 3 * v * v * u * p[1]![i] + 3 * v * u * u * p[2]![i] + u ** 3 * p[3]![i];
  return [f(0), f(1)];
};

type Side = 'far' | 'near';
interface Spot {
  /** Across the layer, and along the layers: x and y for 'down', y and x for 'right'. */
  c: number;
  m: number;
  row: number;
}
/** The distance between two tracks, and between two lines in the same gap. */
const LANE = 10;

export function place<N extends { id: string }>(nodes: N[], links: LinkIn[], o: PlaceOptions): Placed<N> {
  // ── layers: how far each card is from where people come in
  const ids = nodes.map((n) => n.id);
  const known = new Set(ids);
  const level = new Map<string, number>();
  let frontier = o.entry.filter((id) => known.has(id));
  if (!frontier.length && ids.length) frontier = [ids[0]!];
  for (let d = 0; frontier.length; d++) {
    const next: string[] = [];
    for (const id of frontier) {
      if (level.has(id)) continue;
      level.set(id, d);
      for (const e of links) if (e.from === id && !level.has(e.to) && known.has(e.to)) next.push(e.to);
    }
    frontier = [...new Set(next)].filter((id) => !level.has(id));
  }
  const deepest = Math.max(-1, ...level.values());
  for (const id of ids) if (!level.has(id)) level.set(id, deepest + 1);
  const rows: string[][] = [];
  for (const id of ids) (rows[level.get(id)!] ??= []).push(id);

  // ── cards. Worked out as (c, m), c across a layer and m along the layers; turned into x and y at the end.
  const down = o.dir === 'down';
  const C = down ? o.w : o.h;
  const M = down ? o.h : o.w;
  const xy = (c: number, m: number): Pt => (down ? [c, m] : [m, c]);
  const widest = Math.max(1, ...rows.map((r) => r?.length ?? 0));
  const at = new Map<string, Spot>();
  // 'right': a label lies across the gap between two layers, so the gap is at least as wide as the widest of them.
  const gap = down ? o.main : Math.max(o.main, ...links.filter((e) => e.label && level.get(e.to)! - level.get(e.from)! === 1).map((e) => labelWidth(e.label) + 28));
  rows.forEach((row, l) => {
    if (!row) return;
    // A card goes under the cards that lead to it, so the links to the next layer do not cross.
    const pull = (id: string): number => {
      const from = links.filter((e) => e.to === id && e.from !== id && at.has(e.from) && at.get(e.from)!.row < l).map((e) => at.get(e.from)!.c);
      return from.length ? from.reduce((a, b) => a + b, 0) / from.length : Number.POSITIVE_INFINITY;
    };
    const order = row.map((id, i) => ({ id, i, pull: pull(id) })).sort((a, b) => (a.pull === b.pull ? a.i - b.i : a.pull - b.pull));
    order.forEach((k, i) => at.set(k.id, { c: ((widest - row.length) / 2 + i) * (C + o.cross), m: l * (M + gap), row: l }));
  });
  const all = [...at.values()];
  const minC = 0;
  const maxC = Math.max(0, ...all.map((n) => n.c)) + C;
  const forward = down ? Math.PI / 2 : 0;

  const live = links.filter((e) => e.from !== e.to && at.has(e.from) && at.has(e.to));
  const step = (e: LinkIn): number => at.get(e.to)!.row - at.get(e.from)!.row;
  const mid = (id: string): number => at.get(id)!.c + C / 2;
  const hops = live.filter((e) => step(e) === 1);
  const leaves = new Set(hops.map((e) => e.from));
  const arrives = new Set(hops.map((e) => e.to));
  const arcRows = new Set(live.filter((e) => step(e) === 0).map((e) => at.get(e.from)!.row));
  const counts = new Map<string, number>();
  const take = (key: string): number => {
    const n = counts.get(key) ?? 0;
    counts.set(key, n + 1);
    return n;
  };

  interface Geo {
    e: LinkIn;
    back: boolean;
    curve: boolean;
    /** In (c, m). */
    pts: Pt[];
    /** Where the label would like to be, in (c, m), and the way it may slide when that place is taken. */
    label?: Pt;
    slide?: Pt;
  }
  const geo: Geo[] = [];

  // ── links to the next layer, and inside a layer
  for (const e of live) {
    const s = at.get(e.from)!;
    const t = at.get(e.to)!;
    const dl = t.row - s.row;
    if (dl === 1) {
      geo.push({ e, back: false, curve: true, pts: [[s.c + C / 2, s.m + M], [s.c + C / 2, s.m + M + gap * 0.55], [t.c + C / 2, t.m - gap * 0.55], [t.c + C / 2, t.m - 7]] });
    } else if (dl === 0) {
      // Each direction at its own height.
      const up = t.c > s.c;
      const lift = up ? 34 : 74;
      const sc = s.c + C * (up ? 0.72 : 0.28);
      const tc = t.c + C * (up ? 0.28 : 0.72);
      geo.push({ e, back: false, curve: true, pts: [[sc, s.m], [sc, s.m - lift], [tc, t.m - lift], [tc, t.m - 7]] });
    }
  }

  // ── every other link: round the outside
  const outer = (n: Spot, side: Side): boolean => !all.some((x) => x.row === n.row && (side === 'far' ? x.c > n.c : x.c < n.c));
  /** How many links to the next layer a line from `c` out to `side` crosses in the gap after (`from`) or before (`to`) a layer. */
  const crossed = (row: number, which: 'from' | 'to', c: number, side: Side): number =>
    hops.filter((h) => at.get(h[which])!.row === row && (side === 'far' ? Math.max(mid(h.from), mid(h.to)) > c : Math.min(mid(h.from), mid(h.to)) < c)).length;
  const cost = (s: Spot, t: Spot, side: Side): number => {
    const away = side === 'far' ? 2 * maxC - s.c - t.c - 2 * C : s.c + t.c - 2 * minC;
    const leave = outer(s, side) ? 0 : 60 + 1000 * crossed(s.row, 'from', s.c + C / 2, side);
    const reach = outer(t, side) ? 0 : 60 + 1000 * crossed(t.row, 'to', t.c + C / 2, side);
    return away + leave + reach;
  };
  const routed = live
    .filter((e) => step(e) > 1 || step(e) < 0)
    .map((e, i) => {
      const s = at.get(e.from)!;
      const t = at.get(e.to)!;
      const side: Side = cost(s, t, 'near') < cost(s, t, 'far') ? 'near' : 'far';
      return { e, i, s, t, side, sOut: outer(s, side), tOut: outer(t, side), reach: Math.abs(t.row - s.row) * 100_000 + Math.abs(t.c - s.c) };
    })
    // Short links first: they take the inner tracks, so a long link goes round a short one instead of through it.
    .sort((a, b) => a.reach - b.reach || a.i - b.i);
  // 'down': a label sits on the first run of its line, beside the card it leaves. The tracks start past the widest of them.
  const zone: Record<Side, number> = { far: 0, near: 0 };
  if (down) for (const r of routed) if (r.sOut && r.e.label) zone[r.side] = Math.max(zone[r.side], labelWidth(r.e.label) + 16);
  const TRACK = down ? 14 : 26;
  /** Where on the side of a card a line starts or ends. Lines that go on towards the start of the diagram keep to that half of the side. */
  const sideAt = (id: string, n: Spot, side: Side, towardsStart: boolean): number => {
    const k = take(`${id}:${side}:${towardsStart ? 'start' : 'end'}`);
    return n.m + M * (towardsStart ? Math.min(0.46, 0.14 + k * 0.12) : Math.max(0.54, 0.86 - k * 0.12));
  };
  /** Where on the end of a card (its top or bottom for 'down') a line starts or ends: beside the middle when links to the next layer use that. */
  const endAt = (n: Spot, side: Side, middleTaken: boolean, key: string): number => {
    const k = take(key);
    if (!middleTaken) return n.c + C * [0.5, 0.38, 0.62, 0.28, 0.72][Math.min(k, 4)]!;
    return n.c + C * (side === 'far' ? Math.max(0.62, 0.84 - k * 0.1) : Math.min(0.38, 0.16 + k * 0.1));
  };
  for (const r of routed) {
    const { e, s, t, side } = r;
    const sign = side === 'far' ? 1 : -1;
    const track = (side === 'far' ? maxC + (o.clear ?? 0) : minC) + sign * (26 + zone[side] + take(`track:${side}`) * TRACK);
    const towardsStart = t.m < s.m;
    const wide = labelWidth(e.label);
    const pts: Pt[] = [];
    let label: Pt | undefined;
    let from: number;
    if (r.sOut) {
      // Nothing between this card and the outside: straight out of its side.
      from = sideAt(e.from, s, side, towardsStart);
      const c = side === 'far' ? s.c + C : s.c;
      pts.push([c, from], [track, from]);
      label = [c + sign * (8 + wide / 2), from];
    } else {
      // Out of the end of the card, then along the gap after its layer.
      // ('down': these runs carry their labels, so they are a label apart.)
      from = s.m + M + 14 + take(`lane:${s.row}:after`) * (down ? 24 : LANE);
      const c = endAt(s, side, leaves.has(e.from), `${e.from}:after`);
      pts.push([c, s.m + M], [c, from], [track, from]);
      label = [c + sign * (14 + wide / 2), from];
    }
    let to: number;
    if (r.tOut) {
      to = sideAt(e.to, t, side, !towardsStart);
      pts.push([track, to], [side === 'far' ? t.c + C + 7 : t.c - 7, to]);
    } else {
      // Along the gap before its layer (past the arcs of that layer), then in at the end of the card.
      to = t.m - (arcRows.has(t.row) ? 92 : 14) - take(`lane:${t.row}:before`) * LANE;
      const c = endAt(t, side, arrives.has(e.to), `${e.to}:before`);
      pts.push([track, to], [c, to], [c, t.m - 7]);
    }
    // 'right': the tracks run across the picture, one under the other, so a label sits on its own track.
    geo.push({ e, back: t.row < s.row, curve: false, pts, label: down ? label : [track, (from + to) / 2], slide: down ? [sign * 24, 0] : [0, 44] });
  }

  // ── into x and y, labels placed so that no two lie on each other
  const boxes: { x: number; y: number; w: number }[] = [];
  const free = (p: Pt, w: number): boolean => !boxes.some((b) => Math.abs(b.y - p[1]) < 22 && Math.abs(b.x - p[0]) < (b.w + w) / 2 + 4);
  const drawn = geo.map((g) => {
    const pts = g.pts.map(([c, m]) => xy(c, m));
    const wide = labelWidth(g.e.label);
    let spot: Pt;
    if (g.curve) spot = [0.5, 0.36, 0.64, 0.26, 0.74].map((u) => cubicAt(pts, u)).find((p) => free(p, wide)) ?? cubicAt(pts, 0.5);
    else {
      const [c, m] = g.label!;
      const [dc, dm] = g.slide!;
      // A place that is taken: a little further along the same run, on either side for a track.
      const tries = down ? [0, 1, 2, 3, 4, 5, 6] : [0, 1, -1, 2, -2, 3, -3];
      spot = tries.map((k) => xy(c + dc * k, m + dm * k)).find((p) => free(p, wide)) ?? xy(c, m);
    }
    if (g.e.label) boxes.push({ x: spot[0], y: spot[1], w: wide });
    const [a, b] = [pts[pts.length - 2]!, pts[pts.length - 1]!];
    const angle = g.curve ? forward : Math.atan2(b[1] - a[1], b[0] - a[0]);
    return { g, pts, at: spot, angle, wide };
  });

  // ── the whole picture starts at (0, 0)
  const reach: Pt[] = all.flatMap((n) => [xy(n.c, n.m), xy(n.c + C + (o.clear ?? 0), n.m + M)]);
  for (const d of drawn) {
    reach.push(...d.pts);
    if (d.g.e.label) reach.push([d.at[0] - d.wide / 2, d.at[1] - 11], [d.at[0] + d.wide / 2, d.at[1] + 11]);
  }
  const dx = -Math.min(0, ...reach.map((p) => p[0]));
  const dy = -Math.min(0, ...reach.map((p) => p[1]));
  const edges: PlacedLink[] = drawn.map(({ g, pts: raw, at: label, angle }) => {
    const pts = raw.map(([x, y]): Pt => [x + dx, y + dy]);
    const end = pts[pts.length - 1]!;
    return {
      key: `${g.e.from}→${g.e.to}`, from: g.e.from, to: g.e.to, label: g.e.label, ...(g.e.isNew ? { isNew: true } : {}), back: g.back, curve: g.curve, pts,
      d: g.curve ? `M ${n1(pts[0]![0])} ${n1(pts[0]![1])} C ${n1(pts[1]![0])} ${n1(pts[1]![1])}, ${n1(pts[2]![0])} ${n1(pts[2]![1])}, ${n1(pts[3]![0])} ${n1(pts[3]![1])}` : roundedPath(pts),
      head: arrowHead(end[0] + Math.cos(angle) * 7, end[1] + Math.sin(angle) * 7, angle),
      lx: label[0] + dx, ly: label[1] + dy,
    };
  });
  return {
    nodes: nodes.map((n) => {
      const spot = at.get(n.id)!;
      const [x, y] = xy(spot.c, spot.m);
      return { ...n, x: x + dx, y: y + dy };
    }),
    edges,
    width: Math.max(0, ...reach.map((p) => p[0])) + dx,
    height: Math.max(0, ...reach.map((p) => p[1])) + dy,
  };
}
