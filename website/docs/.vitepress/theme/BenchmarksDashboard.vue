<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import VisualParityGallery from './VisualParityGallery.vue';
import {
  BENCHMARK_META,
  HERO_KPIS,
  TOPICS,
  USE_CASES,
  type BarItem,
  type TopicId,
  type Verdict,
} from './benchmarkData';

const TOPIC_ORDER: TopicId[] = ['browser', 'pdf', 'agents', 'e2e'];

const activeTopic = ref<TopicId>('browser');
const activeModeByTopic = ref<Record<TopicId, string>>({
  browser: TOPICS.browser.modes[0].id,
  pdf: TOPICS.pdf.modes[0].id,
  agents: TOPICS.agents.modes[0].id,
  e2e: TOPICS.e2e.modes[0].id,
});
const query = ref('');
const verdict = ref<'all' | Verdict>('all');
const activeUseCase = ref(USE_CASES[0].id);
const copied = ref(false);

const topic = computed(() => TOPICS[activeTopic.value]);
const activeModeId = computed(() => activeModeByTopic.value[activeTopic.value]);
const mode = computed(
  () => topic.value.modes.find((m) => m.id === activeModeId.value) ?? topic.value.modes[0],
);

function selectTopic(id: TopicId) {
  activeTopic.value = id;
  query.value = '';
  verdict.value = 'all';
  if (typeof window !== 'undefined' && window.location.hash !== `#${id}`) {
    history.replaceState(null, '', `#${id}`);
  }
}

function selectMode(modeId: string) {
  activeModeByTopic.value = { ...activeModeByTopic.value, [activeTopic.value]: modeId };
  query.value = '';
  verdict.value = 'all';
}

function barMax(bars: BarItem[]): number {
  const vals = bars.filter((b) => !b.pending).map((b) => b.value);
  return Math.max(1, ...vals);
}

function barWidth(bar: BarItem, max: number): string {
  if (bar.pending || max <= 0) return '0%';
  return `${Math.max(3, Math.min(100, (bar.value / max) * 100))}%`;
}

const filteredRows = computed(() => {
  const q = query.value.trim().toLowerCase();
  return mode.value.rows.filter((row) => {
    if (verdict.value !== 'all' && row.verdict !== verdict.value) return false;
    if (!q) return true;
    const hay = [
      row.id,
      row.group ?? '',
      row.delta ?? '',
      row.note ?? '',
      ...row.cells.map((c) => (typeof c === 'string' ? c : c.text)),
    ]
      .join(' ')
      .toLowerCase();
    return hay.includes(q);
  });
});

const countsByVerdict = computed(() => {
  const rows = mode.value.rows;
  return {
    all: rows.length,
    faster: rows.filter((r) => r.verdict === 'faster').length,
    unchanged: rows.filter((r) => r.verdict === 'unchanged').length,
    slower: rows.filter((r) => r.verdict === 'slower').length,
    pending: rows.filter((r) => r.verdict === 'pending').length,
  };
});

const currentUseCase = computed(
  () => USE_CASES.find((u) => u.id === activeUseCase.value) ?? USE_CASES[0],
);

const activeRepro = computed(() => mode.value.visualParity?.repro ?? topic.value.repro);

async function copyRepro() {
  try {
    await navigator.clipboard.writeText(activeRepro.value);
    copied.value = true;
    setTimeout(() => {
      copied.value = false;
    }, 1500);
  } catch {
    copied.value = false;
  }
}

function syncFromHash() {
  if (typeof window === 'undefined') return;
  const h = window.location.hash.slice(1) as TopicId;
  if (TOPIC_ORDER.includes(h)) activeTopic.value = h;
}

onMounted(() => {
  syncFromHash();
  window.addEventListener('hashchange', syncFromHash);
});

onBeforeUnmount(() => {
  if (typeof window !== 'undefined') {
    window.removeEventListener('hashchange', syncFromHash);
  }
});

watch(activeTopic, () => {
  copied.value = false;
});
</script>

<template>
  <div class="bench-root">
    <!-- Header & Provenance Strip -->
    <header class="bench-header">
      <div class="header-main">
        <h1>Pyro Benchmarks</h1>
        <p class="subtitle">
          Headless browser, HTML &amp; image PDF, AI agent primitives, and E2E locators measured on real harnesses alongside competitor baselines.
        </p>
      </div>
      <div class="header-meta">
        <span class="pill mono">
          {{ BENCHMARK_META.commit }} · {{ BENCHMARK_META.date }} · {{ BENCHMARK_META.host }}
        </span>
        <span class="pill legend-pill">
          <span class="dot pass" /> Measured
          <span class="sep">·</span>
          <span class="dot warn" /> Pending harness run
        </span>
      </div>
    </header>

    <!-- 4 Hero KPI Cards -->
    <section class="kpis" aria-label="Headline benchmark highlights">
      <button
        v-for="kpi in HERO_KPIS"
        :key="kpi.topic"
        type="button"
        class="kpi-card"
        :class="{ active: activeTopic === kpi.topic }"
        @click="selectTopic(kpi.topic)"
      >
        <div class="kpi-eyebrow">{{ kpi.eyebrow }}</div>
        <div class="kpi-val">{{ kpi.value }}</div>
        <div class="kpi-detail">{{ kpi.detail }}</div>
        <div class="kpi-src">Source: <code>{{ kpi.source }}</code></div>
      </button>
    </section>

    <!-- 4 Topic Primary Tabs -->
    <div class="topic-tabs" role="tablist" aria-label="Benchmark categories">
      <button
        v-for="id in TOPIC_ORDER"
        :key="id"
        type="button"
        role="tab"
        :aria-selected="activeTopic === id"
        :class="{ on: activeTopic === id }"
        @click="selectTopic(id)"
      >
        {{ TOPICS[id].label }}
      </button>
    </div>

    <!-- Active Topic Explorer -->
    <section class="panel" :aria-label="topic.title">
      <div class="panel-head">
        <div>
          <h2>{{ topic.title }}</h2>
          <p class="muted-p">{{ topic.subtitle }}</p>
        </div>
        <div v-if="topic.modes.length > 1" class="mode-switch" role="tablist" aria-label="Benchmark view">
          <button
            v-for="m in topic.modes"
            :key="m.id"
            type="button"
            :class="{ on: mode.id === m.id }"
            @click="selectMode(m.id)"
          >
            {{ m.label }}
          </button>
        </div>
      </div>

      <!-- Visual 1:1 Parity Gallery (when active mode provides visual comparisons) -->
      <VisualParityGallery
        v-if="mode.visualParity"
        :cases="mode.visualParity.cases"
        :kind="mode.visualParity.kind"
      />

      <!-- Paired Horizontal Comparison Bars -->
      <div v-if="mode.charts.length" class="charts-grid">
        <div v-for="chart in mode.charts" :key="chart.id" class="chart-card">
          <div class="chart-head">
            <div>
              <h3>{{ chart.title }}</h3>
              <p v-if="chart.subtitle" class="chart-sub">{{ chart.subtitle }}</p>
            </div>
            <span class="status-badge" :class="chart.status === 'measured' ? 'pass' : 'warn'">
              {{ chart.status === 'measured' ? 'Measured' : 'Pending run' }}
            </span>
          </div>

          <div class="bars">
            <div v-for="bar in chart.bars" :key="bar.label" class="bar-row" :class="{ pending: bar.pending }">
              <div class="bar-meta">
                <span class="bar-label">
                  <strong v-if="bar.isPyro">{{ bar.label }}</strong>
                  <template v-else>{{ bar.label }}</template>
                  <span v-if="bar.pill" class="cap-pill">{{ bar.pill }}</span>
                </span>
                <span v-if="bar.pending" class="status-badge warn">Pending run</span>
                <span v-else class="bar-val">
                  <strong>{{ bar.value }} {{ bar.unit }}</strong>
                  <span v-if="bar.note" class="bar-note">({{ bar.note }})</span>
                </span>
              </div>
              <div class="track" :class="{ dashed: bar.pending }">
                <div
                  v-if="!bar.pending"
                  class="fill"
                  :class="bar.tone ?? (bar.isPyro ? 'brand' : 'muted')"
                  :style="{ width: barWidth(bar, barMax(chart.bars)) }"
                />
              </div>
            </div>
          </div>
        </div>
      </div>

      <!-- Full Scenario / Sample Breakdown Table -->
      <div class="table-section">
        <div class="table-controls">
          <div class="table-title">{{ mode.tableTitle }}</div>
          <div class="filters">
            <input
              v-model="query"
              type="search"
              placeholder="Filter scenarios..."
              aria-label="Filter benchmark scenarios"
            />
            <button
              v-for="v in (['all', 'faster', 'unchanged', 'slower', 'pending'] as const)"
              :key="v"
              type="button"
              :class="{ on: verdict === v }"
              @click="verdict = v"
            >
              {{
                {
                  all: `All (${countsByVerdict.all})`,
                  faster: `Faster (${countsByVerdict.faster})`,
                  unchanged: `Unchanged (${countsByVerdict.unchanged})`,
                  slower: `Slower (${countsByVerdict.slower})`,
                  pending: `Pending (${countsByVerdict.pending})`,
                }[v]
              }}
            </button>
          </div>
        </div>

        <div class="scroll">
          <table class="bench-table">
            <thead>
              <tr>
                <th v-for="(h, i) in mode.headers" :key="h" :class="{ r: i > 0 }">{{ h }}</th>
              </tr>
            </thead>
            <tbody>
              <tr v-for="row in filteredRows" :key="row.id">
                <td v-for="(cell, idx) in row.cells" :key="idx" :class="{ r: idx > 0, name: idx === 0 }">
                  <template v-if="idx === 0">
                    <code>{{ typeof cell === 'string' ? cell : cell.text }}</code>
                  </template>
                  <template v-else-if="typeof cell === 'object' && cell.pending">
                    <span class="status-badge warn">{{ cell.text }}</span>
                  </template>
                  <template v-else-if="typeof cell === 'object' && cell.muted">
                    <span class="muted">{{ cell.text }}</span>
                  </template>
                  <template v-else>
                    <strong v-if="idx === 1">{{ typeof cell === 'string' ? cell : cell.text }}</strong>
                    <span v-else :class="{ muted: idx > 1 }">{{ typeof cell === 'string' ? cell : cell.text }}</span>
                    <span
                      v-if="typeof cell === 'object' && cell.diff"
                      class="status-badge inline-diff"
                      :class="cell.diffTone ?? 'neutral'"
                    >
                      {{ cell.diff }}
                    </span>
                  </template>
                </td>
                <td v-if="row.delta !== undefined" class="r">
                  <span
                    class="status-badge"
                    :class="
                      row.verdict === 'faster'
                        ? 'pass'
                        : row.verdict === 'slower'
                          ? 'warn'
                          : row.verdict === 'pending'
                            ? 'warn'
                            : 'neutral'
                    "
                  >
                    {{ row.delta }}
                  </span>
                </td>
              </tr>
              <tr v-if="!filteredRows.length">
                <td :colspan="mode.headers.length" class="empty">No scenarios match the current filter.</td>
              </tr>
            </tbody>
          </table>
        </div>

        <!-- Reproduce Locally + Collapsible Methodology -->
        <div class="repro-bar">
          <div class="repro-label">Reproduce locally</div>
          <div class="repro-cmd-row">
            <pre><code>{{ activeRepro }}</code></pre>
            <button type="button" class="copy-btn" @click="copyRepro">
              {{ copied ? 'Copied' : 'Copy' }}
            </button>
          </div>
        </div>

        <details class="method">
          <summary>Methodology, hardware &amp; statistical notes</summary>
          <p>
            {{ topic.methodology }} Binary SHA-256: <code>{{ BENCHMARK_META.binarySha }}</code>.
            Core 3-way CDP, pagination, and locator benchmarks reflect commit <code>{{ BENCHMARK_META.commit }}</code> ({{ BENCHMARK_META.date }}) on {{ BENCHMARK_META.host }}<template v-if="BENCHMARK_META.isLive && BENCHMARK_META.runUrl"> (<a :href="BENCHMARK_META.runUrl" target="_blank" rel="noreferrer">CI run</a>)</template>; supplementary local-only suites (corpus PDF, JS PDF libs, agent CLI, visual parity) retain their latest recorded baselines.
          </p>
        </details>
      </div>
    </section>

    <!-- Real-World Use Cases Section -->
    <section class="use-cases" aria-label="Real-world use cases">
      <div class="uc-head">
        <h2>Real-World Use Cases</h2>
        <p class="muted-p">
          Compare end-to-end speed, memory, output footprint, and workflow fit across full production scenarios.
        </p>
      </div>

      <div class="uc-cards">
        <button
          v-for="uc in USE_CASES"
          :key="uc.id"
          type="button"
          class="uc-card"
          :class="{ active: activeUseCase === uc.id }"
          @click="activeUseCase = uc.id"
        >
          <div class="uc-card-top">
            <span class="cap-pill">{{ uc.tag }}</span>
            <span class="uc-hl">{{ uc.highlight }}</span>
          </div>
          <div class="uc-title">{{ uc.title }}</div>
          <div class="uc-summary">{{ uc.summary }}</div>
        </button>
      </div>

      <div class="panel uc-detail">
        <div class="uc-detail-head">
          <div>
            <h3>{{ currentUseCase.title }}</h3>
            <p class="muted-p">{{ currentUseCase.summary }}</p>
          </div>
          <button type="button" class="jump-btn" @click="selectTopic(currentUseCase.topic)">
            View {{ TOPICS[currentUseCase.topic].label }} benchmarks →
          </button>
        </div>

        <div class="scroll">
          <table class="bench-table">
            <thead>
              <tr>
                <th>Tool / Stack</th>
                <th>Speed / Throughput</th>
                <th>Memory / Output</th>
                <th>Workflow Fit</th>
                <th class="r">Status</th>
              </tr>
            </thead>
            <tbody>
              <tr v-for="(r, idx) in currentUseCase.rows" :key="r.tool" :class="{ highlight: idx === 0 }">
                <td><strong>{{ r.tool }}</strong></td>
                <td class="mono">{{ r.speed }}</td>
                <td class="mono muted">{{ r.memory }}</td>
                <td class="muted">{{ r.fit }}</td>
                <td class="r">
                  <span
                    class="status-badge"
                    :class="r.status === 'measured' ? 'pass' : r.status === 'partial' ? 'neutral' : 'warn'"
                  >
                    {{ r.status === 'measured' ? 'Measured' : r.status === 'partial' ? 'Partial' : 'Pending run' }}
                  </span>
                </td>
              </tr>
            </tbody>
          </table>
        </div>
      </div>
    </section>
  </div>
</template>

<style scoped>
.bench-root {
  --pass: #1a7f37;
  --warn: #9a6700;
  --muted-bar: var(--vp-c-text-3);
  font-variant-numeric: tabular-nums;
  display: flex;
  flex-direction: column;
  gap: 1.5rem;
}
.dark .bench-root {
  --pass: #3fb950;
  --warn: #d29922;
}

.bench-header {
  display: flex;
  flex-wrap: wrap;
  justify-content: space-between;
  align-items: flex-end;
  gap: 12px;
  border-bottom: 1px solid var(--vp-c-divider);
  padding-bottom: 1rem;
}
.bench-header h1 {
  margin: 0 !important;
  font-size: 1.75rem;
  font-weight: 700;
  line-height: 1.25;
}
.subtitle {
  margin: 0.35rem 0 0;
  color: var(--vp-c-text-2);
  font-size: 0.92rem;
}
.header-meta {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
  align-items: center;
}
.pill {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 4px 10px;
  border-radius: 999px;
  border: 1px solid var(--vp-c-divider);
  background: var(--vp-c-bg-soft);
  font-size: 0.78rem;
  color: var(--vp-c-text-2);
}
.mono {
  font-family: var(--vp-font-family-mono);
}
.dot {
  width: 7px;
  height: 7px;
  border-radius: 50%;
  display: inline-block;
}
.dot.pass {
  background: var(--pass);
}
.dot.warn {
  background: var(--warn);
}
.sep {
  color: var(--vp-c-text-3);
}

.kpis {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(210px, 1fr));
  gap: 10px;
}
.kpi-card {
  text-align: left;
  border: 1px solid var(--vp-c-divider);
  border-radius: 10px;
  padding: 12px 14px;
  background: var(--vp-c-bg-soft);
  cursor: pointer;
  transition: border-color 0.15s, background-color 0.15s;
}
.kpi-card:hover,
.kpi-card.active {
  border-color: var(--vp-c-brand-1);
}
.kpi-card.active {
  background: var(--vp-c-brand-soft);
}
.kpi-eyebrow {
  font-size: 0.78rem;
  color: var(--vp-c-text-2);
  font-weight: 500;
}
.kpi-val {
  font-size: 1.35rem;
  font-weight: 700;
  color: var(--vp-c-brand-1);
  margin: 4px 0;
  line-height: 1.25;
}
.kpi-detail {
  font-size: 0.8rem;
  color: var(--vp-c-text-1);
  line-height: 1.4;
}
.kpi-src {
  margin-top: 6px;
  font-size: 0.74rem;
  color: var(--vp-c-text-3);
}

.topic-tabs {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
}
.topic-tabs button {
  border: 1px solid var(--vp-c-divider);
  border-radius: 8px;
  padding: 7px 14px;
  font-size: 0.92rem;
  font-weight: 600;
  background: var(--vp-c-bg);
  color: var(--vp-c-text-2);
  cursor: pointer;
}
.topic-tabs button:hover {
  border-color: var(--vp-c-brand-1);
  color: var(--vp-c-text-1);
}
.topic-tabs button.on {
  background: var(--vp-c-brand-1);
  border-color: var(--vp-c-brand-1);
  color: #fff;
}

.panel {
  border: 1px solid var(--vp-c-divider);
  border-radius: 12px;
  padding: 16px 18px;
  background: var(--vp-c-bg-soft);
  display: flex;
  flex-direction: column;
  gap: 1.25rem;
}
.panel-head {
  display: flex;
  flex-wrap: wrap;
  justify-content: space-between;
  align-items: flex-start;
  gap: 12px;
  border-bottom: 1px solid var(--vp-c-divider);
  padding-bottom: 12px;
}
.panel-head h2,
.uc-head h2 {
  margin: 0 !important;
  padding: 0 !important;
  border: none !important;
  font-size: 1.15rem !important;
}
.muted-p {
  margin: 4px 0 0;
  font-size: 0.85rem;
  color: var(--vp-c-text-2);
}

.mode-switch {
  display: inline-flex;
  flex-wrap: wrap;
  gap: 4px;
  padding: 3px;
  border-radius: 8px;
  border: 1px solid var(--vp-c-divider);
  background: var(--vp-c-bg);
}
.mode-switch button {
  border: none;
  border-radius: 6px;
  padding: 5px 10px;
  font-size: 0.8rem;
  font-weight: 500;
  background: transparent;
  color: var(--vp-c-text-2);
  cursor: pointer;
}
.mode-switch button.on {
  background: var(--vp-c-brand-soft);
  color: var(--vp-c-brand-1);
  font-weight: 600;
}

.charts-grid {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(300px, 1fr));
  gap: 14px;
}
.chart-card {
  border: 1px solid var(--vp-c-divider);
  border-radius: 10px;
  padding: 14px;
  background: var(--vp-c-bg);
  display: flex;
  flex-direction: column;
  gap: 12px;
}
.chart-head {
  display: flex;
  justify-content: space-between;
  align-items: flex-start;
  gap: 8px;
}
.chart-head h3 {
  margin: 0 !important;
  font-size: 0.9rem !important;
  font-weight: 600;
}
.chart-sub {
  margin: 2px 0 0;
  font-size: 0.78rem;
  color: var(--vp-c-text-3);
}
.bars {
  display: flex;
  flex-direction: column;
  gap: 10px;
}
.bar-row.pending {
  opacity: 0.85;
}
.bar-meta {
  display: flex;
  flex-wrap: wrap;
  justify-content: space-between;
  align-items: baseline;
  gap: 6px;
  font-size: 0.82rem;
  margin-bottom: 4px;
}
.bar-label {
  display: inline-flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px;
}
.bar-val {
  font-family: var(--vp-font-family-mono);
  font-size: 0.8rem;
}
.bar-note {
  color: var(--vp-c-text-2);
  margin-left: 4px;
}
.cap-pill {
  font-size: 0.72rem;
  padding: 1px 6px;
  border-radius: 6px;
  border: 1px solid var(--vp-c-divider);
  background: var(--vp-c-bg-soft);
  color: var(--vp-c-text-2);
  font-weight: 500;
}
.track {
  height: 9px;
  border-radius: 999px;
  background: var(--vp-c-bg-soft);
  overflow: hidden;
}
.track.dashed {
  border: 1px dashed var(--vp-c-divider);
  background: transparent;
}
.fill {
  height: 100%;
  border-radius: 999px;
  transition: width 0.25s ease;
}
.fill.brand {
  background: var(--vp-c-brand-1);
}
.fill.success {
  background: var(--pass);
}
.fill.muted {
  background: var(--muted-bar);
}

.table-section {
  display: flex;
  flex-direction: column;
  gap: 10px;
  border-top: 1px solid var(--vp-c-divider);
  padding-top: 14px;
}
.table-controls {
  display: flex;
  flex-wrap: wrap;
  justify-content: space-between;
  align-items: center;
  gap: 8px;
}
.table-title {
  font-size: 0.92rem;
  font-weight: 600;
}
.filters {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  align-items: center;
}
.filters input {
  border: 1px solid var(--vp-c-divider);
  border-radius: 6px;
  padding: 4px 10px;
  font-size: 0.82rem;
  background: var(--vp-c-bg);
  color: var(--vp-c-text-1);
  min-width: 150px;
}
.filters button {
  border: 1px solid var(--vp-c-divider);
  border-radius: 6px;
  padding: 4px 9px;
  font-size: 0.78rem;
  background: var(--vp-c-bg);
  color: var(--vp-c-text-2);
  cursor: pointer;
}
.filters button.on {
  background: var(--vp-c-brand-soft);
  border-color: var(--vp-c-brand-1);
  color: var(--vp-c-text-1);
  font-weight: 600;
}

.scroll {
  overflow-x: auto;
  border: 1px solid var(--vp-c-divider);
  border-radius: 8px;
  background: var(--vp-c-bg);
}
.bench-table {
  display: table !important;
  table-layout: auto !important;
  width: 100%;
  border-collapse: collapse;
  margin: 0 !important;
  font-size: 0.82rem;
}
.bench-table th,
.bench-table td {
  border: none;
  border-bottom: 1px solid var(--vp-c-divider);
  padding: 7px 10px;
  white-space: normal;
  vertical-align: middle;
}
.bench-table tbody tr:last-child td {
  border-bottom: none;
}
.bench-table tbody tr.highlight {
  background: var(--vp-c-brand-soft) !important;
}
.bench-table th {
  font-weight: 600;
  color: var(--vp-c-text-2);
  text-align: left;
  background: var(--vp-c-bg-soft);
}
.bench-table .r {
  text-align: right;
}
.bench-table .name {
  white-space: normal;
  min-width: 190px;
}
.row-note {
  font-size: 0.74rem;
  color: var(--vp-c-text-3);
  margin-top: 2px;
}
.muted {
  color: var(--vp-c-text-2);
}
.empty {
  text-align: center;
  padding: 18px !important;
  color: var(--vp-c-text-3);
}

.status-badge {
  display: inline-block;
  font-size: 0.74rem;
  font-weight: 600;
  padding: 1px 7px;
  border-radius: 999px;
  border: 1px solid currentColor;
  white-space: nowrap;
}
.status-badge.pass {
  color: var(--pass);
}
.status-badge.warn {
  color: var(--warn);
}
.status-badge.neutral {
  color: var(--vp-c-text-2);
}
.inline-diff {
  margin-left: 6px;
}

.repro-bar {
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.repro-label {
  font-size: 0.78rem;
  font-weight: 600;
  color: var(--vp-c-text-2);
}
.repro-cmd-row {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
  align-items: stretch;
}
.repro-cmd-row pre {
  flex: 1 1 260px;
  margin: 0 !important;
  padding: 8px 12px;
  border-radius: 8px;
  border: 1px solid var(--vp-c-divider);
  background: var(--vp-c-bg);
  overflow-x: auto;
  font-size: 0.78rem;
}
.copy-btn,
.jump-btn {
  border: 1px solid var(--vp-c-divider);
  border-radius: 8px;
  padding: 6px 12px;
  font-size: 0.8rem;
  font-weight: 500;
  background: var(--vp-c-bg);
  color: var(--vp-c-text-1);
  cursor: pointer;
}
.copy-btn:hover,
.jump-btn:hover {
  border-color: var(--vp-c-brand-1);
  color: var(--vp-c-brand-1);
}

.method {
  font-size: 0.82rem;
  color: var(--vp-c-text-2);
}
.method summary {
  cursor: pointer;
  font-weight: 600;
  color: var(--vp-c-text-1);
}
.method p {
  margin: 6px 0 0;
  line-height: 1.5;
}

.use-cases {
  display: flex;
  flex-direction: column;
  gap: 12px;
}
.uc-cards {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(215px, 1fr));
  gap: 10px;
}
.uc-card {
  text-align: left;
  border: 1px solid var(--vp-c-divider);
  border-radius: 10px;
  padding: 12px 14px;
  background: var(--vp-c-bg-soft);
  cursor: pointer;
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.uc-card:hover,
.uc-card.active {
  border-color: var(--vp-c-brand-1);
}
.uc-card.active {
  background: var(--vp-c-brand-soft);
}
.uc-card-top {
  display: flex;
  justify-content: space-between;
  align-items: center;
  gap: 6px;
}
.uc-hl {
  font-size: 0.75rem;
  font-family: var(--vp-font-family-mono);
  color: var(--pass);
  font-weight: 600;
}
.uc-title {
  font-size: 0.88rem;
  font-weight: 600;
}
.uc-summary {
  font-size: 0.78rem;
  color: var(--vp-c-text-2);
  line-height: 1.4;
}
.uc-detail-head {
  display: flex;
  flex-wrap: wrap;
  justify-content: space-between;
  align-items: center;
  gap: 10px;
}
.uc-detail-head h3 {
  margin: 0 !important;
  font-size: 1rem !important;
}
</style>
