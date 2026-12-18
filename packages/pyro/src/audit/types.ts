import type { Profile, Pyro } from '../index.js';

export type Severity = 'critical' | 'serious' | 'moderate' | 'minor' | 'info';

export type Category =
  | 'smoke'
  | 'layout'
  | 'a11y'
  | 'interactivity'
  | 'seo'
  | 'best-practices'
  | 'perf';

export type AuditCheckName =
  | 'smoke'
  | 'layout'
  | 'a11y'
  | 'seo'
  | 'best-practices'
  | 'perf'
  | 'explore';

export interface Finding {
  id: string;
  category: Category;
  severity: Severity;
  message: string;
  hint?: string;
  selector?: string;
  html?: string;
  route: string;
  state?: string;
  viewport?: number;
  helpUrl?: string;
  details?: Record<string, unknown>;
}

export interface InteractiveCandidate {
  index: number;
  selector: string;
  tag: string;
  role: string;
  name: string;
  cursor: string;
  hasClickHandler: boolean;
  hasKeyHandler: boolean;
  hasSemanticRole: boolean;
  focusable: boolean;
  disabled: boolean;
  text: string;
  href?: string;
  isDestructive: boolean;
  rect: { x: number; y: number; width: number; height: number };
}

export interface OverlayDescriptor {
  selector: string;
  role: string;
  tag: string;
  isAriaOverlay: boolean;
  textPreview: string;
  width: number;
  height: number;
}

export interface UiStateSnapshot {
  url: string;
  pathname: string;
  search: string;
  hash: string;
  heading: string;
  activeSelector: string;
  visibleCount: number;
  overlays: OverlayDescriptor[];
  textFingerprint: string;
}

export interface UiStateDiff {
  changed: boolean;
  urlChanged: boolean;
  fromUrl: string;
  toUrl: string;
  headingChanged: boolean;
  focusChanged: boolean;
  domChanged: boolean;
  newOverlays: OverlayDescriptor[];
  closedOverlays: OverlayDescriptor[];
  stateLabel?: string;
}

export interface LayoutOptions {
  widths?: number[];
  viewportHeight?: number;
  ignoreSelectors?: string[];
  appRootSelector?: string;
  requireHeading?: boolean;
  timeout?: number;
}

export interface AxNodeLike {
  nodeId: string;
  ignored?: boolean;
  ignoredReasons?: Array<{ name: string; value?: unknown }>;
  role?: { type: string; value?: string };
  name?: { type: string; value?: string };
  description?: { type: string; value?: string };
  value?: { type: string; value?: unknown };
  properties?: Array<{ name: string; value: { type: string; value?: unknown } }>;
  childIds?: string[];
  parentId?: string;
  backendDOMNodeId?: number;
}

export interface A11yOptions {
  includeAxe?: boolean;
  axeSource?: string;
  axeTags?: string[];
  includeKeyboard?: boolean;
  maxTabs?: number;
  includeAxTree?: boolean;
  timeout?: number;
}

export interface LighthouseLiteOptions {
  includeCoverage?: boolean;
  maxDomNodes?: number;
  maxDomDepth?: number;
  maxUnusedJsPct?: number;
  maxUnusedCssPct?: number;
  maxRequests?: number;
  maxTransferBytes?: number;
}

export interface ExploreOptions {
  maxClicksPerPage?: number;
  maxRepeatedSiblings?: number;
  safeMutations?: boolean;
  destructivePattern?: RegExp;
  checksAfterReveal?: Array<'smoke' | 'layout' | 'a11y'>;
  timeout?: number;
}

export interface CoverageMetrics {
  jsTotalBytes: number;
  jsUsedBytes: number;
  jsUnusedBytes: number;
  jsUnusedPct: number;
  cssTotalRules: number;
  cssUsedRules: number;
  cssUnusedPct: number;
}

export interface LighthouseMetrics {
  domNodes: number;
  maxDomDepth: number;
  requestCount: number;
  failedRequests: number;
  coverage?: CoverageMetrics;
}

export interface RouteReport {
  route: string;
  pattern: string;
  heading: string;
  status: 'ok' | 'fail';
  findings: Finding[];
  discoveredLinks: string[];
  revealedStates: string[];
  screenReaderTranscript?: string;
  liveAnnouncements: string[];
  contactSheetPath?: string;
  metrics?: LighthouseMetrics;
  durationMs: number;
}

export interface AuditReport {
  baseUrl: string;
  startedAt: string;
  durationMs: number;
  checks: AuditCheckName[];
  routesChecked: number;
  statesExplored: number;
  routes: RouteReport[];
  findings: Finding[];
  deduplicatedFindings: Finding[];
  countsBySeverity: Record<Severity, number>;
  countsByCategory: Record<Category, number>;
  artifacts: {
    outDir?: string;
    jsonPath?: string;
    markdownPath?: string;
    htmlPath?: string;
    contactSheets: string[];
  };
}

export interface AuditOptions {
  baseUrl: string;
  routes?: string[];
  routeTreePath?: string;
  pyro?: Pyro;
  bin?: string;
  profile?: { name: string; definition: Profile };
  checks?: AuditCheckName[];
  widths?: number[];
  viewportHeight?: number;
  maxRoutes?: number;
  maxDepth?: number;
  maxPerPattern?: number;
  maxClicksPerPage?: number;
  maxRepeatedSiblings?: number;
  safeMutations?: boolean;
  screenshots?: boolean;
  outDir?: string;
  timeout?: number;
  axeSource?: string;
  ignoreSelectors?: string[];
  resolveParam?: (pattern: string) => Promise<string | undefined>;
}
