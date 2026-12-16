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

interface LiveScenario3 {
  group?: string | null;
  pyro: number | null;
  lightpanda: number | null;
  chrome: number | null;
}

interface LiveScenarioPdf {
  group?: string | null;
  pyro: number | null;
  chrome: number | null;
}

interface LiveBenchData {
  schema: string;
  meta: {
    sha: string;
    shortSha: string;
    date: string;
    dateShort: string;
    subject: string;
    binarySha: string;
    host: string;
    lightpandaVersion: string;
    chromeVersion: string;
    pyroVersion: string;
    runId: string;
    runUrl: string;
    event: string;
  };
  cdp: Record<string, LiveScenario3>;
  pdf: Record<string, LiveScenarioPdf>;
  locators: Record<string, { pyro: number | null; lightpanda: number | null; chrome: number | null }>;
}

const liveModules = import.meta.glob('./bench-live.json', { eager: true }) as Record<string, { default: LiveBenchData }>;
const LIVE: LiveBenchData | null = Object.values(liveModules)[0]?.default ?? null;

export const BENCHMARK_META = {
  date: LIVE?.meta.dateShort || '2026-12-07',
  commit: LIVE?.meta.shortSha || '0cb884193',
  binarySha: LIVE?.meta.binarySha || '08b77aa433ae',
  host: LIVE?.meta.host || 'Apple M5 Max (18 CPUs, macOS 27.2)',
  lightpandaVersion: LIVE?.meta.lightpandaVersion || '1.1.0-nightly.12946',
  isLive: Boolean(LIVE),
  runUrl: LIVE?.meta.runUrl ?? '',
};

function cdpVal(id: string, engine: 'pyro' | 'lightpanda' | 'chrome', fallback: number): number {
  return LIVE?.cdp?.[id]?.[engine] ?? fallback;
}

function pdfVal(id: string, engine: 'pyro' | 'chrome', fallback: number): number {
  return LIVE?.pdf?.[id]?.[engine] ?? fallback;
}

function locVal(id: string, engine: 'pyro' | 'lightpanda' | 'chrome', fallback: number): number;
function locVal(id: string, engine: 'pyro' | 'lightpanda' | 'chrome', fallback: number | null): number | null;
function locVal(id: string, engine: 'pyro' | 'lightpanda' | 'chrome', fallback: number | null): number | null {
  const row = LIVE?.locators?.[id];
  return row ? row[engine] : fallback;
}

function speedupStr(other: number | null, pyro: number): string {
  if (other == null || pyro <= 0) return '';
  const ratio = other / pyro;
  if (ratio >= 1.05) return `${ratio.toFixed(1)}× slower`;
  const inv = pyro / other;
  if (inv >= 1.05) return `${inv.toFixed(1)}× faster`;
  return '~1.0×';
}

function vsNote(other: number | null, pyro: number, label: string): string {
  if (other == null || pyro <= 0) return '';
  const ratio = other / pyro;
  if (ratio >= 1.05) return `${ratio.toFixed(1)}× vs ${label}`;
  const inv = pyro / other;
  if (inv >= 1.05) return `${inv.toFixed(1)}× slower vs ${label}`;
  return `~1.0× vs ${label}`;
}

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

const dom2kPyro = cdpVal('page.navigate.dom2k', 'pyro', 3.527);
const dom2kLp = cdpVal('page.navigate.dom2k', 'lightpanda', 4.778);
const dom2kChrome = cdpVal('page.navigate.dom2k', 'chrome', 16.044);
const targetPyro = cdpVal('target.lifecycle', 'pyro', 0.394);
const targetLp = cdpVal('target.lifecycle', 'lightpanda', 0.984);
const targetChrome = cdpVal('target.lifecycle', 'chrome', 25.962);

const rolePyro = locVal('locator.getByRole.2k', 'pyro', 0.19);
const roleLp = locVal('locator.getByRole.2k', 'lightpanda', 20.29);
const roleChrome = locVal('locator.getByRole.2k', 'chrome', 16.40);
const pwFlowPyro = cdpVal('pw.flow.e2e', 'pyro', 10.569);
const pwFlowLp = cdpVal('pw.flow.e2e', 'lightpanda', 25.165);
const pwFlowChrome = cdpVal('pw.flow.e2e', 'chrome', 83.457);

export const HERO_KPIS: HeroKpi[] = [
  {
    topic: 'browser',
    eyebrow: 'Browser · Pyro vs Lightpanda vs Chrome',
    value: `${(targetLp / targetPyro).toFixed(1)}×–${(targetChrome / targetPyro).toFixed(1)}× faster`,
    detail: `${dom2kPyro.toFixed(2)} ms dom2k (${dom2kLp.toFixed(2)} ms LP, ${dom2kChrome.toFixed(2)} ms Chrome) · ${targetPyro.toFixed(2)} ms target lifecycle (${targetLp.toFixed(2)} ms LP, ${targetChrome.toFixed(2)} ms Chrome)`,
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
    detail: `98.56 ms vs 883.92 ms (open → snapshot -i → click → close) · ${locVal('locator.aria_snapshot', 'pyro', 0.06).toFixed(2)} ms ARIA`,
    source: 'bench/competitors/bench-agents',
  },
  {
    topic: 'e2e',
    eyebrow: 'E2E · Lightpanda, Chrome & Rustwright',
    value: `${Math.round((roleChrome ?? 16.4) / rolePyro)}×–${Math.round((roleLp ?? 20.29) / rolePyro)}× getByRole · ${(pwFlowChrome / pwFlowPyro).toFixed(1)}× flow`,
    detail: `${rolePyro.toFixed(2)} ms getByRole (${(roleChrome ?? 16.4).toFixed(2)} ms Chrome, ${(roleLp ?? 20.29).toFixed(2)} ms LP) · ${pwFlowPyro.toFixed(2)} ms pw.flow (${pwFlowChrome.toFixed(2)} ms Chrome)`,
    source: 'locators-3way & cdp-3way',
  },
];

// 21 raw CDP scenarios from 3-way interleaved run (live CI or fallback baseline).
const RAW_CDP_ROWS: TableRow[] = [
  cdp3Row('connect.ws+getVersion', 'connection', cdpVal('connect.ws+getVersion', 'pyro', 0.240), cdpVal('connect.ws+getVersion', 'lightpanda', 0.960), cdpVal('connect.ws+getVersion', 'chrome', 0.240)),
  cdp3Row('rtt.Browser.getVersion', 'protocol', cdpVal('rtt.Browser.getVersion', 'pyro', 0.018), cdpVal('rtt.Browser.getVersion', 'lightpanda', 0.025), cdpVal('rtt.Browser.getVersion', 'chrome', 0.030)),
  cdp3Row('rtt.Runtime.evaluate', 'protocol', cdpVal('rtt.Runtime.evaluate', 'pyro', 0.018), cdpVal('rtt.Runtime.evaluate', 'lightpanda', 0.029), cdpVal('rtt.Runtime.evaluate', 'chrome', 0.064)),
  cdp3Row('throughput.evaluate.pipelined256', 'protocol', cdpVal('throughput.evaluate.pipelined256', 'pyro', 0.542), cdpVal('throughput.evaluate.pipelined256', 'lightpanda', 1.114), cdpVal('throughput.evaluate.pipelined256', 'chrome', 1.706)),
  cdp3Row('runtime.evaluate.largeValue', 'runtime', cdpVal('runtime.evaluate.largeValue', 'pyro', 0.227), cdpVal('runtime.evaluate.largeValue', 'lightpanda', 0.668), cdpVal('runtime.evaluate.largeValue', 'chrome', 0.817)),
  cdp3Row('runtime.callFunctionOn.small', 'runtime', cdpVal('runtime.callFunctionOn.small', 'pyro', 0.020), cdpVal('runtime.callFunctionOn.small', 'lightpanda', 0.034), cdpVal('runtime.callFunctionOn.small', 'chrome', 0.072)),
  cdp3Row('runtime.callFunctionOn.38KB', 'runtime', cdpVal('runtime.callFunctionOn.38KB', 'pyro', 0.079), cdpVal('runtime.callFunctionOn.38KB', 'lightpanda', 0.263), cdpVal('runtime.callFunctionOn.38KB', 'chrome', 0.336)),
  cdp3Row('runtime.handle+release', 'runtime', cdpVal('runtime.handle+release', 'pyro', 0.042), cdpVal('runtime.handle+release', 'lightpanda', 0.062), cdpVal('runtime.handle+release', 'chrome', 0.131)),
  cdp3Row('dom.querySelectorAll.2k', 'dom', cdpVal('dom.querySelectorAll.2k', 'pyro', 0.079), cdpVal('dom.querySelectorAll.2k', 'lightpanda', 0.097), cdpVal('dom.querySelectorAll.2k', 'chrome', 0.153)),
  cdp3Row('dom.textContent.2k', 'dom', cdpVal('dom.textContent.2k', 'pyro', 0.065), cdpVal('dom.textContent.2k', 'lightpanda', 0.065), cdpVal('dom.textContent.2k', 'chrome', 0.121)),
  cdp3Row('dom.mutate.1k', 'dom', cdpVal('dom.mutate.1k', 'pyro', 0.335), cdpVal('dom.mutate.1k', 'lightpanda', 0.453), cdpVal('dom.mutate.1k', 'chrome', 0.352)),
  cdp3Row('dom.handle.describe+quads', 'dom', cdpVal('dom.handle.describe+quads', 'pyro', 0.086), cdpVal('dom.handle.describe+quads', 'lightpanda', 0.119), cdpVal('dom.handle.describe+quads', 'chrome', 0.265)),
  cdp3Row('page.navigate.about:blank', 'navigation', cdpVal('page.navigate.about:blank', 'pyro', 0.052), cdpVal('page.navigate.about:blank', 'lightpanda', 0.749), cdpVal('page.navigate.about:blank', 'chrome', 1.217)),
  cdp3Row('page.navigate.simple', 'navigation', cdpVal('page.navigate.simple', 'pyro', 0.169), cdpVal('page.navigate.simple', 'lightpanda', 0.807), cdpVal('page.navigate.simple', 'chrome', 2.019)),
  cdp3Row('page.navigate.scripts', 'navigation', cdpVal('page.navigate.scripts', 'pyro', 1.788), cdpVal('page.navigate.scripts', 'lightpanda', 1.611), cdpVal('page.navigate.scripts', 'chrome', 3.726)),
  cdp3Row('page.navigate.dom2k', 'navigation', dom2kPyro, dom2kLp, dom2kChrome),
  cdp3Row('target.lifecycle', 'targets', targetPyro, targetLp, targetChrome),
  cdp3Row('network.fetch20', 'network', cdpVal('network.fetch20', 'pyro', 0.583), cdpVal('network.fetch20', 'lightpanda', 0.492), cdpVal('network.fetch20', 'chrome', 2.323)),
  cdp3Row('fetch.intercept.fulfill', 'network', cdpVal('fetch.intercept.fulfill', 'pyro', 0.137), cdpVal('fetch.intercept.fulfill', 'lightpanda', 0.129), cdpVal('fetch.intercept.fulfill', 'chrome', 0.363)),
  cdp3Row('input.mouse.click', 'input', cdpVal('input.mouse.click', 'pyro', 0.080), cdpVal('input.mouse.click', 'lightpanda', 0.055), cdpVal('input.mouse.click', 'chrome', 0.184)),
  cdp3Row('input.key.type', 'input', cdpVal('input.key.type', 'pyro', 0.042), cdpVal('input.key.type', 'lightpanda', 0.050), cdpVal('input.key.type', 'chrome', 0.182)),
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

const pdfAvoidPyro = pdfVal('pdf.paginate.avoid', 'pyro', 1.817);
const pdfAvoidChrome = pdfVal('pdf.paginate.avoid', 'chrome', 3.861);
const pdfTextPyro = pdfVal('pdf.paginate.text', 'pyro', 5.616);
const pdfTextChrome = pdfVal('pdf.paginate.text', 'chrome', 7.232);
const pdfShrinkPyro = pdfVal('pdf.paginate.shrink', 'pyro', 9.315);
const pdfShrinkChrome = pdfVal('pdf.paginate.shrink', 'chrome', 15.986);

const PDF_HTML_CHROME_ROWS: TableRow[] = [
  { id: 'invoice-25', group: 'invoice', cells: ['25-row HTML invoice (Page.printToPDF)', '1.30 ms · 27.4 KB', { text: '5.08 ms · 72.7 KB', diff: '3.9× slower · 2.7× larger', diffTone: 'pass' }], verdict: 'faster' },
  { id: 'pdf.paginate.avoid', group: 'paginate', cells: ['pdf.paginate.avoid (20p break-inside: avoid)', fmtMs(pdfAvoidPyro), vsPyro(pdfAvoidPyro, pdfAvoidChrome)], verdict: rowVerdict(pdfAvoidPyro, pdfAvoidChrome, null) },
  { id: 'pdf.paginate.text', group: 'paginate', cells: ['pdf.paginate.text (20p Letter lines)', fmtMs(pdfTextPyro), vsPyro(pdfTextPyro, pdfTextChrome)], verdict: rowVerdict(pdfTextPyro, pdfTextChrome, null) },
  { id: 'pdf.paginate.shrink', group: 'paginate', cells: ['pdf.paginate.shrink (1200px shrink-to-fit)', fmtMs(pdfShrinkPyro), vsPyro(pdfShrinkPyro, pdfShrinkChrome)], verdict: rowVerdict(pdfShrinkPyro, pdfShrinkChrome, null) },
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

// E2E Playwright 3-way (Pyro | Lightpanda | Chrome) from cdp-3way + bench-e2e.mjs + TOS
const E2E_PW_ROWS: TableRow[] = [
  cdp3Row('pw.flow.e2e', 'playwright', pwFlowPyro, pwFlowLp, pwFlowChrome),
  cdp3Row('pw.route.fulfill', 'playwright', cdpVal('pw.route.fulfill', 'pyro', 1.463), cdpVal('pw.route.fulfill', 'lightpanda', 15.245), cdpVal('pw.route.fulfill', 'chrome', 49.992)),
  cdp3Row('pw.fill+click+response', 'playwright', cdpVal('pw.fill+click+response', 'pyro', 2.054), cdpVal('pw.fill+click+response', 'lightpanda', 15.669), cdpVal('pw.fill+click+response', 'chrome', 50.039)),
  cdp3Row('pw.newContext+newPage+close', 'playwright', cdpVal('pw.newContext+newPage+close', 'pyro', 1.776), cdpVal('pw.newContext+newPage+close', 'lightpanda', 1.762), cdpVal('pw.newContext+newPage+close', 'chrome', 26.581)),
  cdp3Row('pw.connectOverCDP', 'playwright', cdpVal('pw.connectOverCDP', 'pyro', 0.728), cdpVal('pw.connectOverCDP', 'lightpanda', 1.925), cdpVal('pw.connectOverCDP', 'chrome', 2.444)),
  cdp3Row('pw.goto.scripts', 'playwright', cdpVal('pw.goto.scripts', 'pyro', 2.117), cdpVal('pw.goto.scripts', 'lightpanda', 2.478), cdpVal('pw.goto.scripts', 'chrome', 7.726)),
  cdp3Row('pw.goto.simple', 'playwright', cdpVal('pw.goto.simple', 'pyro', 1.263), cdpVal('pw.goto.simple', 'lightpanda', 1.453), cdpVal('pw.goto.simple', 'chrome', 2.968)),
  cdp3Row('pw.evaluate', 'playwright', cdpVal('pw.evaluate', 'pyro', 0.072), cdpVal('pw.evaluate', 'lightpanda', 0.078), cdpVal('pw.evaluate', 'chrome', 0.178)),
  cdp3Row('pw.locator.textContent.mixed', 'playwright', cdpVal('pw.locator.textContent.mixed', 'pyro', 1.017), cdpVal('pw.locator.textContent.mixed', 'lightpanda', 2.580), cdpVal('pw.locator.textContent.mixed', 'chrome', 1.443)),
  cdp3Row('pw.locator.textContent.2k', 'playwright', cdpVal('pw.locator.textContent.2k', 'pyro', 0.969), cdpVal('pw.locator.textContent.2k', 'lightpanda', 2.476), cdpVal('pw.locator.textContent.2k', 'chrome', 1.367)),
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

// All 13 3-way Locator & DOM scenarios (live CI or fallback baseline)
const mutate2kPyro = locVal('dom.mutate.2k', 'pyro', 0.72);
const mutate2kLp = locVal('dom.mutate.2k', 'lightpanda', 0.90);
const mutate2kChrome = locVal('dom.mutate.2k', 'chrome', 10.42);
const ariaPyro = locVal('locator.aria_snapshot', 'pyro', 0.06);
const ariaLp = locVal('locator.aria_snapshot', 'lightpanda', 2.55);
const ariaChrome = locVal('locator.aria_snapshot', 'chrome', 1.65);

const LOCATORS_3WAY_ROWS: TableRow[] = [
  loc3Row('locator.getByRole.2k', 'locators', rolePyro, roleLp, roleChrome ?? 16.40),
  loc3Row('locator.getByLabel.500', 'locators', locVal('locator.getByLabel.500', 'pyro', 0.19), locVal('locator.getByLabel.500', 'lightpanda', 18.91), locVal('locator.getByLabel.500', 'chrome', 3.47)),
  loc3Row('locator.getByTestId', 'locators', locVal('locator.getByTestId', 'pyro', 0.07), locVal('locator.getByTestId', 'lightpanda', 3.16), locVal('locator.getByTestId', 'chrome', 1.78)),
  loc3Row('locator.getByPlaceholder_title', 'locators', locVal('locator.getByPlaceholder_title', 'pyro', 0.09), locVal('locator.getByPlaceholder_title', 'lightpanda', 2.19), locVal('locator.getByPlaceholder_title', 'chrome', 1.28)),
  loc3Row('locator.text_filter_or', 'locators', locVal('locator.text_filter_or', 'pyro', 0.12), locVal('locator.text_filter_or', 'lightpanda', 2.54), locVal('locator.text_filter_or', 'chrome', 1.49)),
  loc3Row('locator.xpath', 'locators', locVal('locator.xpath', 'pyro', 0.06), locVal('locator.xpath', 'lightpanda', 0.71), locVal('locator.xpath', 'chrome', 1.00)),
  loc3Row('locator.combinators', 'locators', locVal('locator.combinators', 'pyro', 0.07), locVal('locator.combinators', 'lightpanda', 2.61), locVal('locator.combinators', 'chrome', 1.57)),
  loc3Row('locator.click', 'locators', locVal('locator.click', 'pyro', 9.15), locVal('locator.click', 'lightpanda', null), locVal('locator.click', 'chrome', 33.41), 'Lightpanda has no CSS layout or hit-testing'),
  loc3Row('locator.fill_reads', 'locators', locVal('locator.fill_reads', 'pyro', 0.29), locVal('locator.fill_reads', 'lightpanda', 6.07), locVal('locator.fill_reads', 'chrome', 3.70)),
  loc3Row('locator.aria_snapshot', 'locators', ariaPyro, ariaLp, ariaChrome ?? 1.65),
  loc3Row('dom.querySelectorAll.2k', 'dom', locVal('dom.querySelectorAll.2k', 'pyro', 0.13), locVal('dom.querySelectorAll.2k', 'lightpanda', 0.20), locVal('dom.querySelectorAll.2k', 'chrome', 0.33)),
  loc3Row('dom.mutate.1k', 'dom', locVal('dom.mutate.1k', 'pyro', 0.40), locVal('dom.mutate.1k', 'lightpanda', 0.52), locVal('dom.mutate.1k', 'chrome', 5.39)),
  loc3Row('dom.mutate.2k', 'dom', mutate2kPyro, mutate2kLp, mutate2kChrome ?? 10.42),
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

const ctxPyro = cdpVal('pw.newContext+newPage+close', 'pyro', 2.007);
const ctxChrome = cdpVal('pw.newContext+newPage+close', 'chrome', 25.180);

export const TOPICS: Record<TopicId, TopicData> = {
  browser: {
    id: 'browser',
    label: '1 · Browser',
    title: 'Browser: Pyro vs Lightpanda vs Chrome',
    subtitle: 'Fresh 3-way interleaved CDP transport, HTTP wall/CPU, memory, and CPU screenshot rendering.',
    repro: 'bun bench/scripts/cdp-perf.mjs --bin pyro=$PWD/target/release/pyro --bin lightpanda=/path/to/lightpanda --bin chrome=bench/playwright-suite/chrome-serve --rounds 3',
    methodology:
      `3-way interleaved run on ${BENCHMARK_META.date} (${BENCHMARK_META.host}) comparing Pyro (${BENCHMARK_META.commit}) vs Lightpanda (${BENCHMARK_META.lightpandaVersion}) vs Chrome (headless shell). Multipliers next to each value show how much slower/faster that engine is vs Pyro.`,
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
              { label: `Pyro (${BENCHMARK_META.commit})`, value: dom2kPyro, unit: 'ms', note: `${vsNote(dom2kChrome, dom2kPyro, 'Chrome')} · ${vsNote(dom2kLp, dom2kPyro, 'LP')}`, pill: 'JSC + Blitz/Vello', isPyro: true, tone: 'brand' },
              { label: `Lightpanda (${BENCHMARK_META.lightpandaVersion})`, value: dom2kLp, unit: 'ms', note: `${speedupStr(dom2kLp, dom2kPyro)} (no CSS layout)`, pill: 'V8 + Zig' },
              { label: 'Chrome (headless shell)', value: dom2kChrome, unit: 'ms', note: speedupStr(dom2kChrome, dom2kPyro), pill: 'Blink + V8' },
            ],
          },
          {
            id: 'target-lifecycle',
            title: 'Context + Target Create / Enable / Dispose',
            subtitle: 'Lower is better (ms)',
            status: 'measured',
            bars: [
              { label: `Pyro (${BENCHMARK_META.commit})`, value: targetPyro, unit: 'ms', note: `${vsNote(targetLp, targetPyro, 'LP')} · ${vsNote(targetChrome, targetPyro, 'Chrome')}`, isPyro: true, tone: 'brand' },
              { label: `Lightpanda (${BENCHMARK_META.lightpandaVersion})`, value: targetLp, unit: 'ms', note: speedupStr(targetLp, targetPyro) },
              { label: 'Chrome (headless shell)', value: targetChrome, unit: 'ms', note: speedupStr(targetChrome, targetPyro) },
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
              { label: 'Pyro · pdf.paginate.avoid (break-inside)', value: pdfAvoidPyro, unit: 'ms', note: vsNote(pdfAvoidChrome, pdfAvoidPyro, 'Chrome'), isPyro: true, tone: 'brand' },
              { label: 'Chrome · pdf.paginate.avoid', value: pdfAvoidChrome, unit: 'ms', note: speedupStr(pdfAvoidChrome, pdfAvoidPyro) },
              { label: 'Pyro · pdf.paginate.text (20p)', value: pdfTextPyro, unit: 'ms', note: vsNote(pdfTextChrome, pdfTextPyro, 'Chrome'), isPyro: true, tone: 'brand' },
              { label: 'Chrome · pdf.paginate.text (20p)', value: pdfTextChrome, unit: 'ms', note: speedupStr(pdfTextChrome, pdfTextPyro) },
              { label: 'Pyro · pdf.paginate.shrink', value: pdfShrinkPyro, unit: 'ms', note: vsNote(pdfShrinkChrome, pdfShrinkPyro, 'Chrome'), isPyro: true, tone: 'brand' },
              { label: 'Chrome · pdf.paginate.shrink', value: pdfShrinkChrome, unit: 'ms', note: speedupStr(pdfShrinkChrome, pdfShrinkPyro) },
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
              { label: 'Pyro (pw.newContext+newPage+close)', value: ctxPyro, unit: 'ms', note: vsNote(ctxChrome, ctxPyro, 'Chrome'), isPyro: true, tone: 'success' },
              { label: 'Pyro CLI (warm click @ref)', value: 3.99, unit: 'ms', note: '2.8× vs agent-browser', isPyro: true, tone: 'brand' },
              { label: 'agent-browser (warm click @ref)', value: 11.26, unit: 'ms', note: '2.8× slower' },
              { label: 'Chrome / Playwright MCP (context)', value: ctxChrome, unit: 'ms', note: speedupStr(ctxChrome, ctxPyro) },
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
          { id: 'agent.aria', group: 'snapshot', cells: ['In-process ARIA snapshot (locator.aria_snapshot)', fmtMs(ariaPyro), vsPyro(ariaPyro, ariaLp ?? 2.58), vsPyro(ariaPyro, ariaChrome ?? 1.65)], verdict: rowVerdict(ariaPyro, ariaLp, ariaChrome), note: '3-way Lightpanda / Chrome via Playwright ARIA snapshot' },
          { id: 'agent.ctx', group: 'session', cells: ['Isolated context + page + close', fmtMs(ctxPyro), { text: '62.71 ms close', muted: true }, vsPyro(ctxPyro, ctxChrome)], verdict: rowVerdict(ctxPyro, ctxChrome, null) },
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
      `3-way Playwright (pw.*) numbers come from cdp-perf.mjs on ${BENCHMARK_META.date} (${BENCHMARK_META.host}, Pyro ${BENCHMARK_META.commit}). 3-way Locator & DOM mutation (including dom.mutate.1k & dom.mutate.2k) come from bench/competitors/bench-locators-3way.mjs (10 reps, 1 warmup). Rustwright comes from bench/competitors/bench-e2e.mjs. TOS real-app flows come from pyro-tos-e501cef & guide/performance.md.`,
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
              { label: 'Pyro (@povio/pyro/wright)', value: rolePyro, unit: 'ms', note: `${vsNote(roleChrome, rolePyro, 'Chrome')} · ${vsNote(roleLp, rolePyro, 'LP')}`, isPyro: true, tone: 'brand' },
              { label: `Lightpanda (${BENCHMARK_META.lightpandaVersion})`, value: roleLp ?? 20.28, unit: 'ms', note: speedupStr(roleLp, rolePyro) },
              { label: 'Chrome (headless shell)', value: roleChrome ?? 16.39, unit: 'ms', note: speedupStr(roleChrome, rolePyro) },
            ],
          },
          {
            id: 'loc-mutate',
            title: 'DOM Mutation (dom.mutate.1k & dom.mutate.2k)',
            subtitle: 'Lower is better (ms)',
            status: 'measured',
            bars: [
              { label: 'Pyro · dom.mutate.2k', value: mutate2kPyro, unit: 'ms', note: `${vsNote(mutate2kLp, mutate2kPyro, 'LP')} · ${vsNote(mutate2kChrome, mutate2kPyro, 'Chrome')}`, isPyro: true, tone: 'brand' },
              { label: 'Lightpanda · dom.mutate.2k', value: mutate2kLp ?? 0.90, unit: 'ms', note: speedupStr(mutate2kLp, mutate2kPyro) },
              { label: 'Chrome · dom.mutate.2k', value: mutate2kChrome ?? 10.42, unit: 'ms', note: speedupStr(mutate2kChrome, mutate2kPyro) },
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
              { label: 'Pyro (Playwright CDP)', value: pwFlowPyro, unit: 'ms', note: `${vsNote(pwFlowLp, pwFlowPyro, 'LP')} · ${vsNote(pwFlowChrome, pwFlowPyro, 'Chrome')}`, pill: 'Same Playwright API', isPyro: true, tone: 'brand' },
              { label: `Lightpanda (${BENCHMARK_META.lightpandaVersion})`, value: pwFlowLp, unit: 'ms', note: speedupStr(pwFlowLp, pwFlowPyro) },
              { label: 'Chrome (headless shell)', value: pwFlowChrome, unit: 'ms', note: speedupStr(pwFlowChrome, pwFlowPyro) },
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
