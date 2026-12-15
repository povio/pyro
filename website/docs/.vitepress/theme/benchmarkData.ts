export type TopicId = 'browser' | 'pdf' | 'agents' | 'e2e';
export type Verdict = 'faster' | 'unchanged' | 'slower' | 'pending';

export interface TableCellObject {
  text: string;
  diff?: string;
  diffTone?: 'pass' | 'warn' | 'neutral';
  pending?: boolean;
  muted?: boolean;
}

export type TableCell = string | TableCellObject;

export interface BarItem {
  label: string;
  value: number;
  unit: string;
  note?: string;
  pill?: string;
  isPyro?: boolean;
  pending?: boolean;
  tone?: 'brand' | 'success' | 'muted';
}

export interface ChartCard {
  id: string;
  title: string;
  subtitle?: string;
  status: 'measured' | 'pending';
  higherIsBetter?: boolean;
  bars: BarItem[];
}

export interface TableRow {
  id: string;
  group?: string;
  cells: TableCell[];
  delta?: string;
  verdict: Verdict;
  note?: string;
}

export interface VisualParityCase {
  id: string;
  kind: 'page' | 'pdf';
  shortTitle: string;
  title: string;
  description: string;
  width: number;
  height: number;
  dpi?: number;
  ssim: number;
  pixelMatchPct: number;
  mad: number;
  pyroMs: number;
  chromeMs: number;
  pyroSizeKb: number;
  chromeSizeKb: number;
  pyroPages?: number;
  chromePages?: number;
  pyroImg: string;
  chromeImg: string;
  diffImg: string;
}

export interface ModeData {
  id: string;
  label: string;
  charts: ChartCard[];
  visualParity?: {
    kind: 'page' | 'pdf';
    cases: VisualParityCase[];
    repro: string;
  };
  tableTitle: string;
  headers: string[];
  rows: TableRow[];
}

export interface TopicData {
  id: TopicId;
  label: string;
  title: string;
  subtitle: string;
  repro: string;
  methodology: string;
  modes: ModeData[];
}

export interface HeroKpi {
  topic: TopicId;
  eyebrow: string;
  value: string;
  detail: string;
  source: string;
}

export interface UseCaseRow {
  tool: string;
  speed: string;
  memory: string;
  fit: string;
  status: 'measured' | 'partial' | 'pending';
}

export interface UseCase {
  id: string;
  topic: TopicId;
  tag: string;
  title: string;
  summary: string;
  highlight: string;
  rows: UseCaseRow[];
}

export const BENCHMARK_META = {
  date: '2026-12-07',
  commit: '0cb884193',
  binarySha: '08b77aa433ae',
  host: 'Apple M5 Max (18 CPUs, macOS 27.2)',
  lightpandaVersion: '1.1.0-nightly.12946',
};

function fmtMs(v: number): string {
  return v >= 10 ? `${v.toFixed(2)} ms` : v >= 1 ? `${v.toFixed(2)} ms` : `${v.toFixed(3)} ms`;
}

function vsPyro(pyro: number, other: number, suffix = 'ms'): TableCellObject {
  const ratio = other / pyro;
  const inv = pyro / other;
  const text = suffix === 'ms' ? fmtMs(other) : `${other} ${suffix}`;
  if (ratio >= 1.05) {
    return { text, diff: `${ratio.toFixed(1)}× slower`, diffTone: 'pass' };
  }
  if (inv >= 1.05) {
    return { text, diff: `${inv.toFixed(1)}× faster`, diffTone: 'warn' };
  }
  return { text, diff: '~1.0×', diffTone: 'neutral' };
}

function rowVerdict(pyro: number, a: number | null, b: number | null): Verdict {
  const vals = [a, b].filter((x): x is number => x !== null);
  if (vals.some((v) => v / pyro >= 1.05)) return 'faster';
  if (vals.every((v) => pyro / v >= 1.05)) return 'slower';
  return 'unchanged';
}

function cdp3Row(id: string, group: string, pyro: number, lp: number, chrome: number, note?: string): TableRow {
  return {
    id,
    group,
    cells: [id, fmtMs(pyro), vsPyro(pyro, lp), vsPyro(pyro, chrome)],
    verdict: rowVerdict(pyro, lp, chrome),
    note,
  };
}

function loc3Row(id: string, group: string, pyro: number, lp: number | null, chrome: number, note?: string): TableRow {
  return {
    id,
    group,
    cells: [
      id,
      `${pyro.toFixed(2)} ms`,
      lp === null ? { text: 'Unsupported', diff: 'no layout/hit-test', diffTone: 'neutral' } : vsPyro(pyro, lp),
      vsPyro(pyro, chrome),
    ],
    verdict: rowVerdict(pyro, lp, chrome),
    note,
  };
}

export const HERO_KPIS: HeroKpi[] = [
  {
    topic: 'browser',
    eyebrow: 'Browser · Pyro vs Lightpanda vs Chrome',
    value: '2.5×–65.9× faster',
    detail: '3.50 ms dom2k (4.78 ms LP, 16.05 ms Chrome) · 0.39 ms target lifecycle (0.98 ms LP, 25.89 ms Chrome)',
    source: 'cdp-3way & resources-3way',
  },
  {
    topic: 'pdf',
    eyebrow: 'PDF · Chrome, React-PDF, PDFKit, jsPDF',
    value: '3.9× Chrome · 4.7× React-PDF',
    detail: '1.30 ms / 27.4 KB invoice (vs 5.08 ms / 72.7 KB Chrome) · 42×–1,767× images',
    source: 'bench/competitors & bench/pdf',
  },
  {
    topic: 'agents',
    eyebrow: 'Agents · Pyro CLI vs agent-browser',
    value: '9.0× faster cold session',
    detail: '98.56 ms vs 883.92 ms (open → snapshot -i → click → close) · 0.08 ms ARIA',
    source: 'bench/competitors/bench-agents',
  },
  {
    topic: 'e2e',
    eyebrow: 'E2E · Lightpanda, Chrome & Rustwright',
    value: '84×–113× getByRole · 7.9× flow',
    detail: '0.18 ms getByRole (15.09 ms Chrome, 20.28 ms LP) · 10.57 ms pw.flow (83.46 ms Chrome)',
    source: 'locators-3way & cdp-3way',
  },
];

// 21 raw CDP scenarios from fresh 3-way interleaved run (cdp-3way-final.json, 2026-12-07).
const RAW_CDP_ROWS: TableRow[] = [
  cdp3Row('connect.ws+getVersion', 'connection', 0.240, 0.960, 0.240),
  cdp3Row('rtt.Browser.getVersion', 'protocol', 0.018, 0.025, 0.030),
  cdp3Row('rtt.Runtime.evaluate', 'protocol', 0.018, 0.029, 0.064),
  cdp3Row('throughput.evaluate.pipelined256', 'protocol', 0.542, 1.114, 1.706),
  cdp3Row('runtime.evaluate.largeValue', 'runtime', 0.227, 0.668, 0.817),
  cdp3Row('runtime.callFunctionOn.small', 'runtime', 0.020, 0.034, 0.072),
  cdp3Row('runtime.callFunctionOn.38KB', 'runtime', 0.079, 0.263, 0.336),
  cdp3Row('runtime.handle+release', 'runtime', 0.042, 0.062, 0.131),
  cdp3Row('dom.querySelectorAll.2k', 'dom', 0.079, 0.097, 0.153),
  cdp3Row('dom.textContent.2k', 'dom', 0.065, 0.065, 0.121),
  cdp3Row('dom.mutate.1k', 'dom', 0.335, 0.453, 0.352),
  cdp3Row('dom.handle.describe+quads', 'dom', 0.086, 0.119, 0.265),
  cdp3Row('page.navigate.about:blank', 'navigation', 0.052, 0.749, 1.217),
  cdp3Row('page.navigate.simple', 'navigation', 0.169, 0.807, 2.019),
  cdp3Row('page.navigate.scripts', 'navigation', 1.788, 1.611, 3.726),
  cdp3Row('page.navigate.dom2k', 'navigation', 3.527, 4.778, 16.044),
  cdp3Row('target.lifecycle', 'targets', 0.394, 0.984, 25.962),
  cdp3Row('network.fetch20', 'network', 0.583, 0.492, 2.323),
  cdp3Row('fetch.intercept.fulfill', 'network', 0.137, 0.129, 0.363),
  cdp3Row('input.mouse.click', 'input', 0.080, 0.055, 0.184),
  cdp3Row('input.key.type', 'input', 0.042, 0.050, 0.182),
];

const HTTP_AND_RENDER_ROWS: TableRow[] = [
  { id: 'res.nav50', group: 'http', cells: ['50 HTTP navigations (wall)', '67.17 ms', vsPyro(67.17, 76.84), vsPyro(67.17, 171.34)], verdict: 'faster' },
  { id: 'res.ctx20', group: 'http', cells: ['20 context cycles (wall)', '58.49 ms', vsPyro(58.49, 44.27), vsPyro(58.49, 661.64)], verdict: 'faster' },
  { id: 'res.cpu', group: 'http', cells: ['Main process CPU (50 nav + 20 ctx)', '116.78 ms', vsPyro(116.78, 193.16), vsPyro(116.78, 403.16)], verdict: 'faster', note: 'Chrome excludes separate renderer subprocess CPU' },
  { id: 'res.rss_http', group: 'memory', cells: ['Main process peak RSS (HTTP bench)', '106.7 MB', vsPyro(106.7, 31.0, 'MB'), { text: '89.0 MB (main only)', muted: true }], verdict: 'unchanged', note: 'Chrome renderer subprocesses not included in single-PID RSS' },
  { id: 'res.rss_pdf', group: 'memory', cells: ['Max peak RSS (44-doc PDF corpus)', '477 MB', { text: 'N/A (no PDF)', muted: true }, vsPyro(477, 1538, 'MB')], verdict: 'faster' },
  { id: 'render.fullpage.png', group: 'render', cells: ['render.fullpage.png (1280×720)', '27.09 ms (p95 28.09)', { text: 'Unsupported (no paint)', muted: true }, { text: 'Pending', pending: true }], verdict: 'faster' },
  { id: 'render.fullpage.jpeg', group: 'render', cells: ['render.fullpage.jpeg (q=85)', '1.73 ms (p95 8.78)', { text: 'Unsupported (no paint)', muted: true }, { text: 'Pending', pending: true }], verdict: 'faster' },
  { id: 'render.clip.deep_y', group: 'render', cells: ['render.clip.deep_y (y=8000px)', '0.67 ms (p95 1.93)', { text: 'Unsupported (no paint)', muted: true }, { text: 'Pending', pending: true }], verdict: 'faster' },
  { id: 'render.element.deep_y', group: 'render', cells: ['render.element.deep_y (#card-162)', '0.35 ms (p95 1.57)', { text: 'Unsupported (no paint)', muted: true }, { text: 'Pending', pending: true }], verdict: 'faster' },
  { id: 'render.repeat.tiny_mutation', group: 'render', cells: ['render.repeat.tiny_mutation', '0.80 ms (p95 8.09)', { text: 'Unsupported (no paint)', muted: true }, { text: 'Pending', pending: true }], verdict: 'faster' },
  { id: 'render.rich_spans.relayout', group: 'render', cells: ['render.rich_spans.relayout (200 ¶)', '6.53 ms (p95 11.57)', { text: 'Unsupported (no paint)', muted: true }, { text: 'Pending', pending: true }], verdict: 'faster' },
  { id: 'render.pdf.multipage', group: 'render', cells: ['render.pdf.multipage (12 pages · 72 KB)', '7.02 ms (p95 7.37)', { text: 'Unsupported (no PDF)', muted: true }, { text: 'Pending', pending: true }], verdict: 'faster' },
];

const PDF_HTML_CHROME_ROWS: TableRow[] = [
  { id: 'invoice-25', group: 'invoice', cells: ['25-row HTML invoice (Page.printToPDF)', '1.30 ms · 27.4 KB', { text: '5.08 ms · 72.7 KB', diff: '3.9× slower · 2.7× larger', diffTone: 'pass' }], verdict: 'faster' },
  { id: 'pdf.paginate.avoid', group: 'paginate', cells: ['pdf.paginate.avoid (20p break-inside: avoid)', '1.817 ms', vsPyro(1.817, 3.861)], verdict: 'faster' },
  { id: 'pdf.paginate.text', group: 'paginate', cells: ['pdf.paginate.text (20p Letter lines)', '5.616 ms', vsPyro(5.616, 7.232)], verdict: 'faster' },
  { id: 'pdf.paginate.shrink', group: 'paginate', cells: ['pdf.paginate.shrink (1200px shrink-to-fit)', '9.315 ms', vsPyro(9.315, 15.986)], verdict: 'faster' },
  { id: 'corpus.throughput', group: 'corpus', cells: ['44-doc corpus · 6-concurrent throughput', '24.38 docs/s', { text: '9.32 docs/s (base 7.03)', diff: '2.6× slower', diffTone: 'pass' }], verdict: 'faster' },
  { id: 'corpus.median', group: 'corpus', cells: ['44-doc corpus · median PDF time', '7 ms', vsPyro(7, 73)], verdict: 'faster' },
  { id: 'corpus.size', group: 'corpus', cells: ['44-doc corpus · total PDF output size', '1.5 MB', { text: '7.2 MB (base 11.8 MB)', diff: '4.8× larger', diffTone: 'pass' }], verdict: 'faster' },
  { id: 'corpus.rss', group: 'corpus', cells: ['44-doc corpus · max peak RSS', '477 MB', vsPyro(477, 1538, 'MB')], verdict: 'faster' },
  { id: 'doc.invoice-preview', group: 'doc', cells: ['invoice-preview (1p)', '75 ms · 48 KB · 247 MB RSS', { text: '140 ms · 189 KB · 1,206 MB', diff: '1.9× slower · 3.9× larger', diffTone: 'pass' }], verdict: 'faster' },
  { id: 'doc.booking-request-final', group: 'doc', cells: ['booking-request-final (1p)', '42 ms · 29 KB · 374 MB RSS', { text: '106 ms · 140 KB · 1,000 MB', diff: '2.5× slower · 4.8× larger', diffTone: 'pass' }], verdict: 'faster' },
  { id: 'doc.cmr-overflow', group: 'doc', cells: ['cmr-overflow (14p)', '442 ms · 89 KB · 476 MB RSS', { text: '915 ms · 361 KB · 1,082 MB', diff: '2.1× slower · 4.1× larger', diffTone: 'pass' }], verdict: 'faster' },
  { id: 'doc.house-bl-overflowing-table', group: 'doc', cells: ['house-bl-final-overflowing-table (4p)', '176 ms · 35 KB · 343 MB RSS', { text: '158 ms · 143 KB · 1,254 MB', diff: '1.1× faster · 4.1× larger', diffTone: 'neutral' }], verdict: 'unchanged' },
];

const PDF_JS_LIBS_ROWS: TableRow[] = [
  { id: 'js.pyro', group: 'html', cells: ['Pyro (Page.printToPDF)', '1.30 ms (p95 1.43)', '27.4 KB', 'Full HTML + CSS', { text: 'Baseline', diff: 'HTML + CSS engine', diffTone: 'pass' }], verdict: 'faster' },
  { id: 'js.pdfkit', group: 'imperative', cells: ['PDFKit (imperative stream)', '1.83 ms (p95 2.18)', '1.9 KB', { text: 'Imperative (x, y)', muted: true }, { text: '1.83 ms', diff: '1.4× slower', diffTone: 'pass' }], verdict: 'faster' },
  { id: 'js.react-pdf', group: 'custom', cells: ['React-PDF (@react-pdf/renderer)', '6.11 ms (p95 9.48)', '4.0 KB', { text: 'Custom JSX subset', muted: true }, { text: '6.11 ms', diff: '4.7× slower', diffTone: 'pass' }], verdict: 'faster' },
  { id: 'js.pdf-lib', group: 'imperative', cells: ['pdf-lib (low-level JS)', '0.88 ms (p95 1.21)', '1.9 KB', { text: 'Manual drawText()', muted: true }, { text: '0.88 ms', diff: '1.5× faster', diffTone: 'warn' }], verdict: 'slower' },
  { id: 'js.jspdf', group: 'imperative', cells: ['jsPDF (imperative coords)', '0.53 ms (p95 0.78)', '7.2 KB', { text: 'Manual doc.text()', muted: true }, { text: '0.53 ms', diff: '2.5× faster', diffTone: 'warn' }], verdict: 'slower' },
];

const PDF_IMAGE_ROWS: TableRow[] = [
  { id: 'photo-grid-20', group: 'jpeg', cells: ['photo-grid-20 (20× 1600×1200 JPEG)', '4.73 / 2.98 ms · 10,161 KB', { text: '198.49 ms · 11,957 KB', diff: '42.0× slower', diffTone: 'pass' }, { text: '7.72 ms · 11,953 KB', diff: '1.6× slower', diffTone: 'pass' }, { text: '2.36 ms · 11,954 KB', diff: '2.0× faster', diffTone: 'warn' }], verdict: 'faster', note: 'Pyro 17 /DCTDecode vs 20' },
  { id: 'oversized-hero-5', group: 'jpeg', cells: ['oversized-hero-5 (5× 3000×2000 JPEG)', '4.39 / 2.13 ms · 9,425 KB', { text: '147.34 ms · 9,426 KB', diff: '33.5× slower', diffTone: 'pass' }, { text: '4.63 ms · 9,424 KB', diff: '1.1× slower', diffTone: 'pass' }, { text: '1.99 ms · 9,424 KB', diff: '2.2× faster', diffTone: 'warn' }], verdict: 'faster' },
  { id: 'png-opaque-10', group: 'png', cells: ['png-opaque-10 (10× 1200×900 RGB PNG)', '134.66 / 1.64 ms · 6,752 KB', { text: '386.28 ms · 6,495 KB', diff: '2.9× slower', diffTone: 'pass' }, { text: '447.77 ms · 6,493 KB', diff: '3.3× slower', diffTone: 'pass' }, { text: '17.78 ms · 6,494 KB', diff: '7.6× faster cold', diffTone: 'warn' }], verdict: 'faster', note: 'Pyro warm is 1.64 ms' },
  { id: 'png-alpha-10', group: 'png', cells: ['png-alpha-10 (10× 600×600 RGBA PNG)', '37.48 / 0.54 ms · 1,679 KB', { text: '133.61 ms · 1,763 KB', diff: '3.6× slower', diffTone: 'pass' }, { text: '173.75 ms · 1,631 KB', diff: '4.6× slower', diffTone: 'pass' }, { text: '82.83 ms · 1,647 KB', diff: '2.2× slower', diffTone: 'pass' }], verdict: 'faster' },
  { id: 'mixed-jpeg-png', group: 'mixed', cells: ['mixed-jpeg-png (10 JPEG + 10 RGBA PNG)', '39.40 / 1.52 ms · 5,054 KB', { text: '186.63 ms · 5,140 KB', diff: '4.7× slower', diffTone: 'pass' }, { text: '174.06 ms · 5,007 KB', diff: '4.4× slower', diffTone: 'pass' }, { text: '83.46 ms · 5,023 KB', diff: '2.1× slower', diffTone: 'pass' }], verdict: 'faster' },
  { id: 'repeated-jpeg-50', group: 'dedup', cells: ['repeated-jpeg-50 (1 JPEG × 50 draws)', '0.53 / 0.31 ms · 626 KB', { text: '928.89 ms · 631 KB', diff: '1,767× slower', diffTone: 'pass' }, { text: '0.99 ms · 625 KB', diff: '1.9× slower', diffTone: 'pass' }, { text: '3.83 ms · 31,172 KB', diff: '7.3× slower · 50× larger', diffTone: 'pass' }], verdict: 'faster' },
];

// E2E Playwright 3-way (Pyro | Lightpanda | Chrome) from cdp-3way-opt.json + bench-e2e.mjs + TOS
const E2E_PW_ROWS: TableRow[] = [
  cdp3Row('pw.flow.e2e', 'playwright', 10.569, 25.165, 83.457),
  cdp3Row('pw.route.fulfill', 'playwright', 1.463, 15.245, 49.992),
  cdp3Row('pw.fill+click+response', 'playwright', 2.054, 15.669, 50.039),
  cdp3Row('pw.newContext+newPage+close', 'playwright', 1.776, 1.762, 26.581),
  cdp3Row('pw.connectOverCDP', 'playwright', 0.728, 1.925, 2.444),
  cdp3Row('pw.goto.scripts', 'playwright', 2.117, 2.478, 7.726),
  cdp3Row('pw.goto.simple', 'playwright', 1.263, 1.453, 2.968),
  cdp3Row('pw.evaluate', 'playwright', 0.072, 0.078, 0.178),
  cdp3Row('pw.locator.textContent.mixed', 'playwright', 1.017, 2.580, 1.443),
  cdp3Row('pw.locator.textContent.2k', 'playwright', 0.969, 2.476, 1.367),
  {
    id: 'e2e.matched_form_200',
    group: 'rustwright',
    cells: [
      'Matched form + 200-row table flow',
      '12.59 ms (@povio/pyro/wright)',
      { text: '100.02 ms (Rustwright + Chrome)', diff: '7.9× slower', diffTone: 'pass' },
      vsPyro(12.59, 66.37),
    ],
    verdict: 'faster',
    note: 'bench/competitors/bench-e2e.mjs (Rustwright runs over Chromium CDP)',
  },
  {
    id: 'tos.pyro_run.booted',
    group: 'tos',
    cells: [
      'TOS close-position · Pyro.run (booted)',
      '2.75 ms',
      { text: 'N/A (no Pyro.run)', muted: true },
      { text: '34.2 ms (Playwright CDP)', diff: '12.4× slower', diffTone: 'pass' },
    ],
    verdict: 'faster',
  },
  {
    id: 'tos.pyro_run.fresh',
    group: 'tos',
    cells: [
      'TOS close-position · Pyro.run (fresh)',
      '8.60 ms',
      { text: 'N/A (no Pyro.run)', muted: true },
      { text: '34.2 ms (Playwright CDP)', diff: '4.0× slower', diffTone: 'pass' },
    ],
    verdict: 'faster',
  },
  {
    id: 'tos.wright.fresh',
    group: 'tos',
    cells: [
      'TOS close-position · @povio/pyro/wright',
      '14.70 ms',
      { text: 'N/A', muted: true },
      { text: '42.5 ms (41–44 ms CDP)', diff: '2.9× slower', diffTone: 'pass' },
    ],
    verdict: 'faster',
  },
];

// All 13 fresh 3-way Locator & DOM scenarios (locators-3way-final2.json, 2026-12-07)
const LOCATORS_3WAY_ROWS: TableRow[] = [
  loc3Row('locator.getByRole.2k', 'locators', 0.19, 20.29, 16.40),
  loc3Row('locator.getByLabel.500', 'locators', 0.19, 18.91, 3.47),
  loc3Row('locator.getByTestId', 'locators', 0.07, 3.16, 1.78),
  loc3Row('locator.getByPlaceholder_title', 'locators', 0.09, 2.19, 1.28),
  loc3Row('locator.text_filter_or', 'locators', 0.12, 2.54, 1.49),
  loc3Row('locator.xpath', 'locators', 0.06, 0.71, 1.00),
  loc3Row('locator.combinators', 'locators', 0.07, 2.61, 1.57),
  loc3Row('locator.click', 'locators', 9.15, null, 33.41, 'Lightpanda has no CSS layout or hit-testing'),
  loc3Row('locator.fill_reads', 'locators', 0.29, 6.07, 3.70),
  loc3Row('locator.aria_snapshot', 'locators', 0.06, 2.55, 1.65),
  loc3Row('dom.querySelectorAll.2k', 'dom', 0.13, 0.20, 0.33),
  loc3Row('dom.mutate.1k', 'dom', 0.40, 0.52, 5.39),
  loc3Row('dom.mutate.2k', 'dom', 0.72, 0.90, 10.42),
];

// Visual 1:1 parity captures (Pyro vs Chrome) from bench/competitors/bench-visual-parity.ts (2026-12-15)
export const VISUAL_PAGE_CASES: VisualParityCase[] = [
  {
    id: 'page-login',
    kind: 'page',
    shortTitle: 'Login Card',
    title: 'Login Card (Flexbox, Gradient & Shadow)',
    description: 'Centered card with linear-gradient backdrop, border-radius, box-shadow, form inputs, and Lato webfont.',
    width: 1280,
    height: 720,
    ssim: 0.9972,
    pixelMatchPct: 99.71,
    mad: 0.48,
    pyroMs: 0.23,
    chromeMs: 62.82,
    pyroSizeKb: 190.4,
    chromeSizeKb: 228.9,
    pyroImg: '/benchmark-visuals/page-login-pyro.png',
    chromeImg: '/benchmark-visuals/page-login-chrome.png',
    diffImg: '/benchmark-visuals/page-login-diff.png',
  },
  {
    id: 'page-dashboard',
    kind: 'page',
    shortTitle: 'SaaS Dashboard',
    title: 'SaaS Dashboard (4-Column Grid & 300-Row Table)',
    description: 'Flex header, 4-column metric grid, status pills, and 300-row data table at 1280×720.',
    width: 1280,
    height: 720,
    ssim: 0.9946,
    pixelMatchPct: 98.24,
    mad: 0.81,
    pyroMs: 0.28,
    chromeMs: 34.69,
    pyroSizeKb: 196.7,
    chromeSizeKb: 96.9,
    pyroImg: '/benchmark-visuals/page-dashboard-pyro.png',
    chromeImg: '/benchmark-visuals/page-dashboard-chrome.png',
    diffImg: '/benchmark-visuals/page-dashboard-diff.png',
  },
  {
    id: 'page-article',
    kind: 'page',
    shortTitle: 'Editorial Article',
    title: 'Editorial Article (Long-Form Typography)',
    description: 'Multi-section article with headings, paragraphs, inline styles, and Lato webfont shaping.',
    width: 1280,
    height: 720,
    ssim: 0.9785,
    pixelMatchPct: 95.89,
    mad: 2.28,
    pyroMs: 0.39,
    chromeMs: 44.86,
    pyroSizeKb: 347.6,
    chromeSizeKb: 132.9,
    pyroImg: '/benchmark-visuals/page-article-pyro.png',
    chromeImg: '/benchmark-visuals/page-article-chrome.png',
    diffImg: '/benchmark-visuals/page-article-diff.png',
  },
];

export const VISUAL_PDF_CASES: VisualParityCase[] = [
  {
    id: 'pdf-invoice',
    kind: 'pdf',
    shortTitle: '25-Row Invoice',
    title: '25-Row HTML Invoice (A4 · Page.printToPDF)',
    description: 'The exact 25-row HTML/CSS invoice from bench-pdf.mjs — @page { size: A4; margin: 16mm } with preferCSSPageSize: true.',
    width: 1190,
    height: 1684,
    dpi: 144,
    ssim: 1.0,
    pixelMatchPct: 100.0,
    mad: 0.01,
    pyroMs: 1.26,
    chromeMs: 4.56,
    pyroSizeKb: 27.4,
    chromeSizeKb: 72.7,
    pyroPages: 1,
    chromePages: 1,
    pyroImg: '/benchmark-visuals/pdf-invoice-pyro.png',
    chromeImg: '/benchmark-visuals/pdf-invoice-chrome.png',
    diffImg: '/benchmark-visuals/pdf-invoice-diff.png',
  },
  {
    id: 'pdf-report',
    kind: 'pdf',
    shortTitle: 'Fleet Report',
    title: 'Executive Fleet Report (CSS Grid, Bars & Badges)',
    description: 'Modern A4 report with @page { size: A4; margin: 14mm }, dark banner, 4-column CSS Grid KPIs, progress bars, table, and callout.',
    width: 1190,
    height: 1684,
    dpi: 144,
    ssim: 0.9997,
    pixelMatchPct: 99.91,
    mad: 0.04,
    pyroMs: 1.63,
    chromeMs: 7.27,
    pyroSizeKb: 40.8,
    chromeSizeKb: 98.8,
    pyroPages: 1,
    chromePages: 1,
    pyroImg: '/benchmark-visuals/pdf-report-pyro.png',
    chromeImg: '/benchmark-visuals/pdf-report-chrome.png',
    diffImg: '/benchmark-visuals/pdf-report-diff.png',
  },
  {
    id: 'pdf-paginate',
    kind: 'pdf',
    shortTitle: 'Multi-Page Audit',
    title: 'Multi-Page Audit (break-inside: avoid Pagination)',
    description: '24 avoid-break cards paginated across 3 A4 pages via @page { size: A4; margin: 14mm } — matching page count, margins, and layout.',
    width: 1190,
    height: 1684,
    dpi: 144,
    ssim: 0.9996,
    pixelMatchPct: 99.87,
    mad: 0.06,
    pyroMs: 1.65,
    chromeMs: 5.83,
    pyroSizeKb: 29.0,
    chromeSizeKb: 58.6,
    pyroPages: 3,
    chromePages: 3,
    pyroImg: '/benchmark-visuals/pdf-paginate-pyro.png',
    chromeImg: '/benchmark-visuals/pdf-paginate-chrome.png',
    diffImg: '/benchmark-visuals/pdf-paginate-diff.png',
  },
];

const VISUAL_PAGE_ROWS: TableRow[] = VISUAL_PAGE_CASES.map((c) => ({
  id: c.id,
  group: 'visual-page',
  cells: [
    c.title,
    `${c.pixelMatchPct.toFixed(2)}% (SSIM ${c.ssim.toFixed(4)})`,
    `${c.pyroMs.toFixed(2)} ms`,
    vsPyro(c.pyroMs, c.chromeMs),
  ],
  verdict: 'faster',
}));

const VISUAL_PDF_ROWS: TableRow[] = VISUAL_PDF_CASES.map((c) => ({
  id: c.id,
  group: 'visual-pdf',
  cells: [
    c.title,
    `${c.pixelMatchPct.toFixed(2)}% · ${c.pyroPages}/${c.chromePages}p`,
    `${c.pyroMs.toFixed(2)} ms · ${c.pyroSizeKb.toFixed(1)} KB`,
    {
      text: `${c.chromeMs.toFixed(2)} ms · ${c.chromeSizeKb.toFixed(1)} KB`,
      diff: `${(c.chromeMs / c.pyroMs).toFixed(1)}× slower · ${(c.chromeSizeKb / c.pyroSizeKb).toFixed(1)}× larger`,
      diffTone: 'pass',
    },
  ],
  verdict: 'faster',
}));

export const TOPICS: Record<TopicId, TopicData> = {
  browser: {
    id: 'browser',
    label: '1 · Browser',
    title: 'Browser: Pyro vs Lightpanda vs Chrome',
    subtitle: 'Fresh 3-way interleaved CDP transport, HTTP wall/CPU, memory, and CPU screenshot rendering.',
    repro: 'bun bench/scripts/cdp-perf.mjs --bin pyro=$PWD/target/release/pyro --bin lightpanda=/path/to/lightpanda --bin chrome=bench/playwright-suite/chrome-serve --rounds 3',
    methodology:
      'Fresh 3-way interleaved run on 2026-12-07 (Apple M5 Max, 18 CPUs, macOS 27.2) comparing Pyro (0cb884193) vs Lightpanda (1.1.0-nightly.12946) vs Chrome (headless shell). Multipliers next to each value show how much slower/faster that engine is vs Pyro.',
    modes: [
      {
        id: 'cdp',
        label: 'CDP Perf (21 scenarios)',
        charts: [
          {
            id: 'nav-dom2k',
            title: '2,000-Row Page Navigate (page.navigate.dom2k)',
            subtitle: 'Lower is better (ms)',
            status: 'measured',
            bars: [
              { label: 'Pyro (0cb884193)', value: 3.497, unit: 'ms', note: '4.6× vs Chrome · 1.4× vs LP', pill: 'JSC + Blitz/Vello', isPyro: true, tone: 'brand' },
              { label: 'Lightpanda (1.1.0-nightly)', value: 4.781, unit: 'ms', note: '1.4× slower (no CSS layout)', pill: 'V8 + Zig' },
              { label: 'Chrome (headless shell)', value: 16.047, unit: 'ms', note: '4.6× slower', pill: 'Blink + V8' },
            ],
          },
          {
            id: 'target-lifecycle',
            title: 'Context + Target Create / Enable / Dispose',
            subtitle: 'Lower is better (ms)',
            status: 'measured',
            bars: [
              { label: 'Pyro (0cb884193)', value: 0.393, unit: 'ms', note: '2.5× vs LP · 65.9× vs Chrome', isPyro: true, tone: 'brand' },
              { label: 'Lightpanda (1.1.0-nightly)', value: 0.981, unit: 'ms', note: '2.5× slower' },
              { label: 'Chrome (headless shell)', value: 25.886, unit: 'ms', note: '65.9× slower' },
            ],
          },
        ],
        tableTitle: 'All 21 Raw CDP Scenarios (Pyro · Lightpanda · Chrome)',
        headers: ['Scenario', 'Pyro', 'Lightpanda (vs Pyro)', 'Chrome (vs Pyro)'],
        rows: RAW_CDP_ROWS,
      },
      {
        id: 'http-render',
        label: 'HTTP, Memory & Render',
        charts: [
          {
            id: 'http-nav50',
            title: '50 HTTP Navigations (Wall Time)',
            subtitle: 'Lower is better (ms)',
            status: 'measured',
            bars: [
              { label: 'Pyro', value: 67.17, unit: 'ms', note: '2.6× faster vs Chrome', isPyro: true, tone: 'brand' },
              { label: 'Lightpanda (1.1.0-nightly)', value: 76.84, unit: 'ms', note: '1.1× slower', pill: 'No CSS layout' },
              { label: 'Chrome (headless shell)', value: 171.34, unit: 'ms', note: '2.6× slower' },
            ],
          },
          {
            id: 'ctx-20',
            title: '20 Context Create / Navigate / Close Cycles',
            subtitle: 'Lower is better (ms)',
            status: 'measured',
            bars: [
              { label: 'Pyro', value: 58.49, unit: 'ms', note: '11.3× faster vs Chrome', isPyro: true, tone: 'brand' },
              { label: 'Lightpanda (1.1.0-nightly)', value: 44.27, unit: 'ms', note: '1.3× faster' },
              { label: 'Chrome (headless shell)', value: 661.64, unit: 'ms', note: '11.3× slower' },
            ],
          },
        ],
        tableTitle: '3-Way HTTP Wall/CPU, Peak RSS & 7 Fresh CPU Render Scenarios',
        headers: ['Benchmark', 'Pyro', 'Lightpanda (vs Pyro)', 'Chrome (vs Pyro)'],
        rows: HTTP_AND_RENDER_ROWS,
      },
      {
        id: 'visual-pages',
        label: 'Visual 1:1 (Pyro vs Chrome)',
        charts: [],
        visualParity: {
          kind: 'page',
          cases: VISUAL_PAGE_CASES,
          repro: 'bun bench/competitors/bench-visual-parity.ts',
        },
        tableTitle: 'Web Page Visual Parity Summary (1280×720 · Page.captureScreenshot)',
        headers: ['Page Fixture', 'Pixel Match (SSIM)', 'Pyro', 'Chrome (vs Pyro)'],
        rows: VISUAL_PAGE_ROWS,
      },
    ],
  },

  pdf: {
    id: 'pdf',
    label: '2 · PDF',
    title: 'PDF: Pyro Page.printToPDF vs Chrome & JS PDF Libraries',
    subtitle: 'HTML → PDF compared separately against Chrome (timings & sizes), JS PDF libraries, and 6 image-embedding workloads.',
    repro: 'bun bench/competitors/bench-pdf.mjs && bun bench/scripts/cdp-perf.mjs --bin pyro=$PWD/target/release/pyro --bin chrome=bench/playwright-suite/chrome-serve --filter "^pdf\\."',
    methodology:
      '25-row invoice timings & sizes come from bench/competitors/bench-pdf.mjs (5 reps, 1 warmup). 20-page pagination scenarios (pdf.paginate.*) come from cdp-perf.mjs (3 rounds). 44-doc corpus totals come from bench/pdf-results/summary.md. Image embedding comes from bench/pdf/bench-images-pdflib.mjs.',
    modes: [
      {
        id: 'html-chrome',
        label: 'HTML → PDF (Pyro vs Chrome)',
        charts: [
          {
            id: 'pdf-paginate',
            title: '20-Page HTML → PDF Pagination (pdf.paginate.*)',
            subtitle: 'Lower is better (ms)',
            status: 'measured',
            bars: [
              { label: 'Pyro · pdf.paginate.avoid (break-inside)', value: 1.817, unit: 'ms', note: '2.1× faster', isPyro: true, tone: 'brand' },
              { label: 'Chrome · pdf.paginate.avoid', value: 3.861, unit: 'ms', note: '2.1× slower' },
              { label: 'Pyro · pdf.paginate.text (20p)', value: 5.616, unit: 'ms', note: '1.3× faster', isPyro: true, tone: 'brand' },
              { label: 'Chrome · pdf.paginate.text (20p)', value: 7.232, unit: 'ms', note: '1.3× slower' },
              { label: 'Pyro · pdf.paginate.shrink', value: 9.315, unit: 'ms', note: '1.7× faster', isPyro: true, tone: 'brand' },
              { label: 'Chrome · pdf.paginate.shrink', value: 15.986, unit: 'ms', note: '1.7× slower' },
            ],
          },
          {
            id: 'pdf-sizes',
            title: 'PDF Output Size Comparison (Pyro vs Chrome)',
            subtitle: 'Lower is better (KB) · 44-doc corpus total: 1.5 MB Pyro vs 7.2 MB Chrome (4.8× smaller)',
            status: 'measured',
            bars: [
              { label: 'Pyro · 25-row invoice (1p)', value: 27.4, unit: 'KB', note: '2.7× smaller · 1.26 ms', isPyro: true, tone: 'success' },
              { label: 'Chrome · 25-row invoice (1p)', value: 72.7, unit: 'KB', note: '4.56 ms' },
              { label: 'Pyro · invoice-preview (1p)', value: 48, unit: 'KB', note: '3.9× smaller · 75 ms', isPyro: true, tone: 'success' },
              { label: 'Chrome · invoice-preview (1p)', value: 189, unit: 'KB', note: '140 ms' },
              { label: 'Pyro · cmr-overflow (14p)', value: 89, unit: 'KB', note: '4.1× smaller · 442 ms', isPyro: true, tone: 'success' },
              { label: 'Chrome · cmr-overflow (14p)', value: 361, unit: 'KB', note: '915 ms' },
            ],
          },
        ],
        tableTitle: 'HTML → PDF (Page.printToPDF): Pyro vs Chrome (Timings & Output Sizes)',
        headers: ['Workload / Metric', 'Pyro', 'Chrome (vs Pyro)'],
        rows: PDF_HTML_CHROME_ROWS,
      },
      {
        id: 'js-libs',
        label: 'JS PDF Libs (25-Row Invoice)',
        charts: [
          {
            id: 'invoice-ms',
            title: '25-Row Invoice Generation Time (median ms)',
            subtitle: 'Pyro renders full HTML + CSS; JS libs use imperative/custom APIs',
            status: 'measured',
            bars: [
              { label: 'jsPDF (imperative coords)', value: 0.53, unit: 'ms', pill: 'No HTML/CSS' },
              { label: 'pdf-lib (low-level JS)', value: 0.88, unit: 'ms', pill: 'No HTML/CSS' },
              { label: 'Pyro (Page.printToPDF)', value: 1.30, unit: 'ms', note: '1.4× vs PDFKit · 4.7× vs React-PDF', pill: 'Full HTML + CSS', isPyro: true, tone: 'brand' },
              { label: 'PDFKit (imperative stream)', value: 1.83, unit: 'ms', pill: 'No HTML/CSS' },
              { label: 'React-PDF (@react-pdf/renderer)', value: 6.11, unit: 'ms', pill: 'Custom JSX subset' },
            ],
          },
          {
            id: 'invoice-size',
            title: 'Invoice Output Size (KB)',
            subtitle: 'Lower is better (KB)',
            status: 'measured',
            bars: [
              { label: 'PDFKit / pdf-lib', value: 1.9, unit: 'KB', pill: 'Raw primitives' },
              { label: 'React-PDF', value: 4.0, unit: 'KB', pill: 'Custom JSX' },
              { label: 'jsPDF', value: 7.2, unit: 'KB', pill: 'Raw primitives' },
              { label: 'Pyro (full HTML + CSS)', value: 27.4, unit: 'KB', note: '2.7× smaller than Chrome', isPyro: true, tone: 'success' },
            ],
          },
        ],
        tableTitle: '25-Row Invoice — Pyro Page.printToPDF vs JS PDF Libraries',
        headers: ['Engine', 'Median', 'Output Size', 'Authoring Model', 'vs Pyro'],
        rows: PDF_JS_LIBS_ROWS,
      },
      {
        id: 'images',
        label: 'Image Embedding (6 workloads)',
        charts: [
          {
            id: 'photo-grid-20',
            title: 'photo-grid-20 (20× 1600×1200 JPEGs · Cold ms)',
            subtitle: 'Lower is better (ms)',
            status: 'measured',
            bars: [
              { label: 'PDFKit (imperative)', value: 2.36, unit: 'ms', pill: 'No HTML/CSS' },
              { label: 'Pyro (default / HTML+CSS)', value: 4.73, unit: 'ms', note: '42× Chrome · 2.98 ms warm · 10.16 MB', isPyro: true, tone: 'brand' },
              { label: 'pdf-lib (low-level JS)', value: 7.72, unit: 'ms', pill: 'No HTML/CSS' },
              { label: 'Chrome (printToPDF)', value: 198.49, unit: 'ms', note: '11.96 MB', pill: 'HTML + CSS' },
            ],
          },
          {
            id: 'png-alpha-10',
            title: 'png-alpha-10 (10× 600×600 RGBA PNGs · Cold ms)',
            subtitle: 'Lower is better (ms)',
            status: 'measured',
            bars: [
              { label: 'Pyro (default / HTML+CSS)', value: 37.48, unit: 'ms', note: '0.54 ms warm · 2.2× vs PDFKit', isPyro: true, tone: 'brand' },
              { label: 'PDFKit', value: 82.83, unit: 'ms' },
              { label: 'Chrome (printToPDF)', value: 133.61, unit: 'ms' },
              { label: 'pdf-lib', value: 173.75, unit: 'ms' },
            ],
          },
        ],
        tableTitle: 'All 6 PDF Image-Embedding Workloads (Pyro vs Chrome vs pdf-lib vs PDFKit)',
        headers: ['Workload', 'Pyro (Cold / Warm · Size)', 'Chrome (vs Pyro)', 'pdf-lib (vs Pyro)', 'PDFKit (vs Pyro)'],
        rows: PDF_IMAGE_ROWS,
      },
      {
        id: 'visual-pdf',
        label: 'Visual 1:1 (Pyro vs Chrome)',
        charts: [],
        visualParity: {
          kind: 'pdf',
          cases: VISUAL_PDF_CASES,
          repro: 'bun bench/competitors/bench-visual-parity.ts',
        },
        tableTitle: 'PDF Visual Parity Summary (A4 · Page.printToPDF rasterized at 144 DPI)',
        headers: ['PDF Fixture', 'Pixel Match · Pages', 'Pyro (ms · size)', 'Chrome (vs Pyro)'],
        rows: VISUAL_PDF_ROWS,
      },
    ],
  },

  agents: {
    id: 'agents',
    label: '3 · Agents',
    title: 'Agents: Pyro CLI & MCP vs agent-browser vs Playwright MCP',
    subtitle: 'Cold CLI loop (open → snapshot -i → click → close), warm step latency, ARIA snapshots, and install footprint.',
    repro: 'bun bench/competitors/bench-agents.mjs',
    methodology:
      'CLI loop timings come from bench/competitors/bench-agents.mjs (3 cold sessions + 5 warm reps on 2026-12-07), comparing Pyro CLI against agent-browser v0.45.0 driving chrome-headless-shell. Sub-millisecond Pyro primitives come from locators-3way.json and cdp-3way.json.',
    modes: [
      {
        id: 'primitives',
        label: 'CLI Loop & Primitives',
        charts: [
          {
            id: 'agent-cli-cold',
            title: 'Cold Agent CLI Session (open → snapshot -i → click → close)',
            subtitle: 'Lower is better (ms)',
            status: 'measured',
            bars: [
              { label: 'Pyro CLI (Rust daemon)', value: 98.56, unit: 'ms', note: '9.0× faster · open 46.09 ms', pill: 'Single binary', isPyro: true, tone: 'brand' },
              { label: 'agent-browser (Chromium daemon)', value: 883.92, unit: 'ms', note: '9.0× slower · open 779.82 ms', pill: '~150–300 MB+ Chromium' },
            ],
          },
          {
            id: 'agent-ctx',
            title: 'Warm CLI Click & Isolated Context Lifecycle',
            subtitle: 'Lower is better (ms)',
            status: 'measured',
            bars: [
              { label: 'Pyro (pw.newContext+newPage+close)', value: 2.007, unit: 'ms', note: '12.5× vs Chrome', isPyro: true, tone: 'success' },
              { label: 'Pyro CLI (warm click @ref)', value: 3.99, unit: 'ms', note: '2.8× vs agent-browser', isPyro: true, tone: 'brand' },
              { label: 'agent-browser (warm click @ref)', value: 11.26, unit: 'ms', note: '2.8× slower' },
              { label: 'Chrome / Playwright MCP (context)', value: 25.18, unit: 'ms', note: '12.5× slower' },
            ],
          },
        ],
        tableTitle: 'Agent CLI Loop, Primitives & Install Footprint',
        headers: ['Agent Capability / Step', 'Pyro CLI & MCP', 'agent-browser (vs Pyro)', 'Chrome / Playwright MCP (vs Pyro)'],
        rows: [
          { id: 'agent.cli_loop', group: 'loop', cells: ['Cold session (open → snapshot -i → click → close)', '98.56 ms', vsPyro(98.56, 883.92), { text: 'N/A (MCP)', muted: true }], verdict: 'faster' },
          { id: 'agent.cli_open', group: 'loop', cells: ['Cold daemon start + open <url>', '46.09 ms', vsPyro(46.09, 779.82), { text: 'N/A (MCP)', muted: true }], verdict: 'faster' },
          { id: 'agent.cli_snap_cold', group: 'snapshot', cells: ['Cold snapshot -i (first turn)', '8.47 ms', vsPyro(8.47, 14.28), { text: 'Pending', pending: true }], verdict: 'faster' },
          { id: 'agent.cli_snap_warm', group: 'snapshot', cells: ['Warm snapshot -i (open session)', '4.26 ms', vsPyro(4.26, 5.83), { text: 'Pending', pending: true }], verdict: 'faster' },
          { id: 'agent.cli_click_warm', group: 'action', cells: ['Warm click @ref (open session)', '3.99 ms', vsPyro(3.99, 11.26), { text: 'Pending', pending: true }], verdict: 'faster' },
          { id: 'agent.aria', group: 'snapshot', cells: ['In-process ARIA snapshot (locator.aria_snapshot)', '0.06 ms', vsPyro(0.06, 2.58), vsPyro(0.06, 1.65)], verdict: 'faster', note: '3-way Lightpanda / Chrome via Playwright ARIA snapshot' },
          { id: 'agent.ctx', group: 'session', cells: ['Isolated context + page + close', '2.007 ms', { text: '62.71 ms close', muted: true }, vsPyro(2.007, 25.180)], verdict: 'faster' },
          { id: 'agent.footprint', group: 'install', cells: ['Install footprint (browser included)', 'Single binary (no Chromium)', { text: '~150–300 MB+ Chromium', diff: 'External binary', diffTone: 'pass' }, { text: '~150–300 MB+ Chromium', diff: 'External binary', diffTone: 'pass' }], verdict: 'faster' },
        ],
      },
    ],
  },

  e2e: {
    id: 'e2e',
    label: '4 · E2E',
    title: 'E2E: Pyro vs Lightpanda vs Chrome (+ Rustwright)',
    subtitle: 'Fresh 3-way Playwright flows, Rustwright comparison, TOS real-app benchmarks, and all 13 3-way Locator & DOM mutation tests.',
    repro: 'bun bench/competitors/bench-locators-3way.mjs',
    methodology:
      '3-way Playwright (pw.*) numbers come from cdp-3way.json (3 interleaved rounds). 3-way Locator & DOM mutation (including dom.mutate.1k & dom.mutate.2k) come from bench/competitors/bench-locators-3way.mjs (10 reps, 1 warmup). Rustwright comes from bench/competitors/bench-e2e.mjs. TOS real-app flows come from pyro-tos-e501cef & guide/performance.md.',
    modes: [
      {
        id: 'locators-3way',
        label: '3-Way Locators & DOM (13 scenarios)',
        charts: [
          {
            id: 'loc-role',
            title: 'getByRole on 2,000-Row Table (locator.getByRole.2k)',
            subtitle: 'Lower is better (ms)',
            status: 'measured',
            bars: [
              { label: 'Pyro (@povio/pyro/wright)', value: 0.20, unit: 'ms', note: '82× vs Chrome · 101× vs Lightpanda', isPyro: true, tone: 'brand' },
              { label: 'Lightpanda (1.1.0-nightly)', value: 20.28, unit: 'ms', note: '101.4× slower' },
              { label: 'Chrome (headless shell)', value: 16.39, unit: 'ms', note: '82.0× slower' },
            ],
          },
          {
            id: 'loc-mutate',
            title: 'DOM Mutation (dom.mutate.1k & dom.mutate.2k)',
            subtitle: 'Lower is better (ms)',
            status: 'measured',
            bars: [
              { label: 'Pyro · dom.mutate.2k', value: 0.72, unit: 'ms', note: '1.3× vs LP · 14.5× vs Chrome', isPyro: true, tone: 'brand' },
              { label: 'Lightpanda · dom.mutate.2k', value: 0.90, unit: 'ms', note: '1.3× slower' },
              { label: 'Chrome · dom.mutate.2k', value: 10.42, unit: 'ms', note: '14.5× slower' },
            ],
          },
        ],
        tableTitle: 'All 13 3-Way E2E Locator, XPath, ARIA & DOM Mutation Benchmarks',
        headers: ['Scenario', 'Pyro', 'Lightpanda (vs Pyro)', 'Chrome (vs Pyro)'],
        rows: LOCATORS_3WAY_ROWS,
      },
      {
        id: 'playwright-vs-chrome',
        label: 'Playwright Flows, Rustwright & TOS (14 scenarios)',
        charts: [
          {
            id: 'pw-e2e-flow',
            title: 'Full Playwright Form E2E Flow (pw.flow.e2e)',
            subtitle: 'Lower is better (ms)',
            status: 'measured',
            bars: [
              { label: 'Pyro (Playwright CDP)', value: 10.681, unit: 'ms', note: '2.2× vs LP · 7.8× vs Chrome', pill: 'Same Playwright API', isPyro: true, tone: 'brand' },
              { label: 'Lightpanda (1.1.0-nightly)', value: 23.574, unit: 'ms', note: '2.2× slower' },
              { label: 'Chrome (headless shell)', value: 83.300, unit: 'ms', note: '7.8× slower' },
            ],
          },
          {
            id: 'rw-flow',
            title: 'Matched Form + 200-Row Table Flow (incl. Rustwright)',
            subtitle: 'Lower is better (ms)',
            status: 'measured',
            bars: [
              { label: '@povio/pyro/wright (Pyro)', value: 12.59, unit: 'ms', note: '5.3× vs Playwright · 7.9× vs Rustwright', isPyro: true, tone: 'brand' },
              { label: 'playwright-core (Chrome)', value: 66.37, unit: 'ms', note: '5.3× slower' },
              { label: 'rustwright (Chrome)', value: 100.02, unit: 'ms', note: '7.9× slower' },
            ],
          },
        ],
        tableTitle: '3-Way Playwright Flows, Rustwright & TOS Real-App Benchmarks',
        headers: ['Scenario / Driver', 'Pyro', 'Lightpanda / Rustwright (vs Pyro)', 'Chrome (vs Pyro)'],
        rows: E2E_PW_ROWS,
      },
    ],
  },
};

export const USE_CASES: UseCase[] = [
  {
    id: 'e2e-saas',
    topic: 'e2e',
    tag: 'E2E',
    title: 'Signed-in SaaS E2E Suite (2,000 tests)',
    summary: 'Boot & sign in once, copy-on-write fork clean pages per test, and execute flows without Chromium IPC chatter.',
    highlight: '2.75 ms/test · 82× getByRole',
    rows: [
      { tool: 'Pyro (--fork + Pyro.run)', speed: '2.75 ms/test (booted) · 0.20 ms getByRole', memory: '~3.5 ms fork() · ~20 ms 0.8s app boot', fit: 'One round trip per test, zero Chromium', status: 'measured' },
      { tool: 'Pyro (@povio/pyro/wright)', speed: '12.59 ms (form+200 rows) · 10.68 ms (pw.flow)', memory: 'Shared browser + boot pools', fit: 'Drop-in Playwright imports, zero rewrites', status: 'measured' },
      { tool: 'Lightpanda (Playwright CDP)', speed: '23.57 ms (pw.flow, 2.2× slower) · 20.28 ms getByRole (101× slower)', memory: 'No click hit-testing or layout', fit: 'DOM/JS only — no visual assertions', status: 'measured' },
      { tool: 'Chrome / Rustwright', speed: '83.30 ms (pw.flow, 7.8× slower) · 100.02 ms Rustwright (7.9× slower)', memory: '25.18 ms context lifecycle + Chromium RAM', fit: 'Full Chromium dev/GUI fidelity', status: 'measured' },
    ],
  },
  {
    id: 'pdf-pipeline',
    topic: 'pdf',
    tag: 'PDF',
    title: 'Invoice, Booking & Image-Rich PDF Pipeline',
    summary: 'Render existing HTML/Tailwind/SVG templates to compact vector PDFs with XObject deduplication and low RSS.',
    highlight: '1.30 ms invoice · 3.9×–4.7× faster',
    rows: [
      { tool: 'Pyro (Page.printToPDF)', speed: '1.30 ms invoice · 24.38 docs/s · 4.73 ms (20-JPEG)', memory: '27.4 KB invoice · 477 MB max peak RSS', fit: 'Reuse web HTML/CSS/Tailwind templates', status: 'measured' },
      { tool: 'Chrome (printToPDF)', speed: '5.08 ms invoice (3.9× slower) · 9.32 docs/s (2.6× slower)', memory: '72.7 KB invoice (2.7× larger) · 1,538 MB peak RSS', fit: 'Full HTML/CSS, heavy Chromium footprint', status: 'measured' },
      { tool: 'PDFKit / pdf-lib / jsPDF', speed: '1.83 / 0.88 / 0.53 ms invoice', memory: '1.9 / 1.9 / 7.2 KB invoice (31.2 MB PDFKit dedup)', fit: 'Imperative (x, y) calls — no HTML/CSS layout', status: 'measured' },
      { tool: 'React-PDF (@react-pdf/renderer)', speed: '6.11 ms invoice (4.7× slower)', memory: '4.0 KB invoice', fit: 'Custom <View>/<Text> JSX subset (no Grid/Tailwind)', status: 'measured' },
    ],
  },
  {
    id: 'ai-agents',
    topic: 'agents',
    tag: 'Agents',
    title: 'Parallel AI Coding & Browsing Agents',
    summary: 'Sub-millisecond ARIA snapshots, hit-tested @eN clicks, and CPU screenshots with locked origin security policies.',
    highlight: '9.0× cold CLI · 98.56 vs 883.92 ms',
    rows: [
      { tool: 'Pyro CLI & MCP', speed: '98.56 ms cold CLI · 3.99 ms warm click · 0.06 ms ARIA', memory: '2.01 ms context · single binary (no Chromium)', fit: 'Native quiet settle, origin/file locks, stored profiles', status: 'measured' },
      { tool: 'agent-browser (Chromium)', speed: '883.92 ms cold CLI (9.0× slower) · 11.26 ms warm click (2.8× slower)', memory: '~150–300 MB+ external Chromium', fit: 'CLI compatible with pyro open/snapshot', status: 'measured' },
      { tool: 'Playwright MCP + Chrome', speed: '25.18 ms context (12.5× slower) · 1.65 ms ARIA (27.5× slower)', memory: '~150–300 MB+ external Chromium', fit: 'Standard MCP + Chromium', status: 'partial' },
    ],
  },
  {
    id: 'spa-scraping',
    topic: 'browser',
    tag: 'Browser',
    title: 'SPA Extraction + Visual Verification',
    summary: 'Execute client-rendered JavaScript, intercept network requests, compute real layout geometry, and capture screenshots.',
    highlight: '72.2 ms nav50 · 2.3× faster Chrome',
    rows: [
      { tool: 'Pyro', speed: '67.17 ms (50 HTTP navs) · 3.53 ms (dom2k) · 1.73 ms JPEG', memory: '106.7 MB HTTP / 477 MB PDF peak RSS', fit: 'Full CSS layout (Stylo/Taffy) + Vello screenshots', status: 'measured' },
      { tool: 'Lightpanda (1.1.0-nightly)', speed: '76.99 ms (50 HTTP navs) · 4.82 ms (dom2k)', memory: '30.7 MB HTTP peak RSS', fit: 'Fast DOM/JS only — no CSS layout or screenshots', status: 'measured' },
      { tool: 'Chrome (headless shell)', speed: '162.84 ms (50 HTTP navs, 2.3× slower) · 16.11 ms (dom2k, 3.4× slower)', memory: '1,538 MB (44-doc PDF peak RSS)', fit: 'Reference browser, highest memory/startup cost', status: 'measured' },
    ],
  },
];
