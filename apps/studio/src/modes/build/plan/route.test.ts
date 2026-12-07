import { describe, expect, test } from 'bun:test';
import { linksOf } from '@/sim/app';
import { MAIN_SPEC } from '@/sim/world/base';
import { cubicAt, labelWidth, place } from './route';
import type { LinkIn, Placed, PlaceOptions, Pt } from './route';

type Box = { x: number; y: number; w: number; h: number };
const inside = (p: Pt, b: Box, pad = 1): boolean => p[0] > b.x + pad && p[0] < b.x + b.w - pad && p[1] > b.y + pad && p[1] < b.y + b.h - pad;
/** Points along every line of a placed diagram, a few pixels apart. */
function samples(g: Placed<{ id: string }>): { key: string; p: Pt }[] {
  const out: { key: string; p: Pt }[] = [];
  for (const e of g.edges) {
    if (e.curve) for (let u = 0; u <= 1.0001; u += 0.02) out.push({ key: e.key, p: cubicAt(e.pts, u) });
    else {
      for (let i = 1; i < e.pts.length; i++) {
        const [a, b] = [e.pts[i - 1]!, e.pts[i]!];
        const n = Math.max(1, Math.ceil(Math.hypot(b[0] - a[0], b[1] - a[1]) / 4));
        for (let k = 0; k <= n; k++) out.push({ key: e.key, p: [a[0] + ((b[0] - a[0]) * k) / n, a[1] + ((b[1] - a[1]) * k) / n] });
      }
    }
  }
  return out;
}
/** Lines that run behind a card, and labels that lie on a card or on each other. */
function faults(g: Placed<{ id: string }>, o: PlaceOptions): string[] {
  const cards: Box[] = g.nodes.map((n) => ({ x: n.x, y: n.y, w: o.w, h: o.h }));
  const out = new Set<string>();
  for (const s of samples(g)) if (cards.some((c) => inside(s.p, c))) out.add(`line ${s.key} runs behind a card`);
  const labels = g.edges.filter((e) => e.label).map((e) => ({ key: e.key, x: e.lx - labelWidth(e.label) / 2, y: e.ly - 10, w: labelWidth(e.label), h: 20 }));
  for (const l of labels) {
    if (cards.some((c) => l.x < c.x + c.w - 1 && l.x + l.w > c.x + 1 && l.y < c.y + c.h - 1 && l.y + l.h > c.y + 1)) out.add(`label of ${l.key} lies on a card`);
    for (const m of labels) if (m !== l && l.x < m.x + m.w && l.x + l.w > m.x && l.y < m.y + m.h && l.y + l.h > m.y) out.add(`labels of ${[l.key, m.key].sort().join(' and ')} lie on each other`);
  }
  if (g.nodes.some((n) => n.x < 0 || n.y < 0) || g.edges.some((e) => e.pts.some((p) => p[0] < -0.5 || p[1] < -0.5 || p[0] > g.width + 0.5 || p[1] > g.height + 0.5))) out.add('something lies outside the picture');
  return [...out];
}
/** How many times two lines cross (sampled). */
function crossings(g: Placed<{ id: string }>): number {
  const segs = g.edges.map((e) => {
    const pts: Pt[] = e.curve ? Array.from({ length: 41 }, (_, i) => cubicAt(e.pts, i / 40)) : e.pts;
    return { key: e.key, from: e.from, to: e.to, pts };
  });
  const hit = (a: Pt, b: Pt, c: Pt, d: Pt): boolean => {
    const side = (p: Pt, q: Pt, r: Pt) => (q[0] - p[0]) * (r[1] - p[1]) - (q[1] - p[1]) * (r[0] - p[0]);
    const [d1, d2, d3, d4] = [side(c, d, a), side(c, d, b), side(a, b, c), side(a, b, d)];
    return d1 * d2 < -1e-6 && d3 * d4 < -1e-6;
  };
  let n = 0;
  for (let i = 0; i < segs.length; i++) {
    for (let j = i + 1; j < segs.length; j++) {
      const [a, b] = [segs[i]!, segs[j]!];
      let crossed = false;
      for (let x = 1; x < a.pts.length && !crossed; x++) for (let y = 1; y < b.pts.length && !crossed; y++) crossed = hit(a.pts[x - 1]!, a.pts[x]!, b.pts[y - 1]!, b.pts[y]!);
      if (crossed) n++;
    }
  }
  return n;
}

const merge = (list: LinkIn[]): LinkIn[] => {
  const out = new Map<string, LinkIn>();
  for (const e of list) {
    const key = `${e.from}→${e.to}`;
    const hit = out.get(key);
    out.set(key, hit ? { ...hit, label: hit.label.includes(e.label) ? hit.label : `${hit.label} · ${e.label}` } : e);
  }
  return [...out.values()];
};

describe('place', () => {
  const routes = Object.keys(MAIN_SPEC.routes);
  const nodes = routes.map((id) => ({ id }));
  const links = merge(linksOf(MAIN_SPEC).map((l) => ({ from: l.from, to: l.to, label: l.label })));
  const entry = routes.filter((r) => MAIN_SPEC.routes[r]!.auth === 'public');
  const sitemap: PlaceOptions = { dir: 'down', w: 212, h: 181, main: 78, cross: 44, entry };
  const flow: PlaceOptions = { dir: 'right', w: 312, h: 246, main: 150, cross: 56, entry };

  test('the sitemap of the demo app: no line behind a card, no label on a card or on another label', () => {
    const g = place(nodes, links, sitemap);
    expect(g.edges).toHaveLength(links.length);
    expect(faults(g, sitemap)).toEqual([]);
    // Back-links go round the outside: to the side of every card.
    const left = Math.min(...g.nodes.map((n) => n.x));
    const right = Math.max(...g.nodes.map((n) => n.x)) + sitemap.w;
    for (const e of g.edges.filter((x) => x.back)) expect(e.pts.some((p) => p[0] < left - 20 || p[0] > right + 20)).toBe(true);
    expect(g.edges.filter((e) => e.back).length).toBeGreaterThan(2);
    // Tidy enough: lines cross at most a few times.
    expect(crossings(g)).toBeLessThanOrEqual(3);
  });

  test('all links as a flow, left to right: the same rules hold', () => {
    const g = place(nodes, links, flow);
    expect(faults(g, flow)).toEqual([]);
    const g2 = place(nodes, links, { ...flow, clear: 70 });
    expect(faults(g2, flow)).toEqual([]);
    expect(g2.height).toBeGreaterThanOrEqual(g.height);
  });

  test('parallel tracks keep a distance, and each link has a track of its own', () => {
    const g = place(nodes, links, sitemap);
    const right = Math.max(...g.nodes.map((n) => n.x)) + sitemap.w;
    const left = Math.min(...g.nodes.map((n) => n.x));
    const tracks = (side: (x: number) => boolean) => g.edges.filter((e) => !e.curve).map((e) => e.pts.map((p) => p[0]).filter(side)).filter((xs) => xs.length).map((xs) => (side(right + 100) ? Math.max(...xs) : Math.min(...xs)));
    for (const xs of [tracks((x) => x > right + 20), tracks((x) => x < left - 20)]) {
      const sorted = [...xs].sort((a, b) => a - b);
      for (let i = 1; i < sorted.length; i++) expect(sorted[i]! - sorted[i - 1]!).toBeGreaterThanOrEqual(10);
    }
  });

  test('a chain, a loop back to the start, and a card nobody links to', () => {
    const g = place([{ id: 'a' }, { id: 'b' }, { id: 'c' }, { id: 'lost' }], [{ from: 'a', to: 'b', label: 'Next' }, { from: 'b', to: 'c', label: 'Next' }, { from: 'c', to: 'a', label: 'Start over' }, { from: 'a', to: 'c', label: 'Skip' }], { ...sitemap, entry: ['a'] });
    expect(faults(g, sitemap)).toEqual([]);
    expect(g.edges.find((e) => e.key === 'c→a')!.back).toBe(true);
    expect(g.edges.find((e) => e.key === 'a→c')!.back).toBe(false);
    expect(g.nodes.find((n) => n.id === 'lost')!.y).toBeGreaterThan(g.nodes.find((n) => n.id === 'c')!.y);
    expect(place([], [], sitemap)).toEqual({ nodes: [], edges: [], width: 0, height: 0 });
  });
});
