<script setup lang="ts">
import { withBase } from 'vitepress';
import { computed, ref, watch } from 'vue';
import type { VisualParityCase } from './benchmarkData';

const props = defineProps<{
  cases: VisualParityCase[];
  kind: 'page' | 'pdf';
}>();

type ViewMode = 'side-by-side' | 'slider' | 'diff';

const activeId = ref(props.cases[0]?.id ?? '');
const viewMode = ref<ViewMode>('side-by-side');
const sliderPos = ref(50);
const lightbox = ref<{ src: string; caption: string } | null>(null);

watch(
  () => props.cases,
  (list) => {
    if (!list.some((c) => c.id === activeId.value)) {
      activeId.value = list[0]?.id ?? '';
    }
    sliderPos.value = 50;
  },
);

const active = computed(() => props.cases.find((c) => c.id === activeId.value) ?? props.cases[0]);

const speedup = computed(() => {
  if (!active.value || active.value.pyroMs <= 0) return '';
  const r = active.value.chromeMs / active.value.pyroMs;
  return r >= 1.05 ? `${r.toFixed(1)}× faster` : '~1.0×';
});

const sizeRatio = computed(() => {
  if (!active.value || active.value.kind !== 'pdf' || active.value.pyroSizeKb <= 0) return '';
  const r = active.value.chromeSizeKb / active.value.pyroSizeKb;
  return r >= 1.05 ? `${r.toFixed(1)}× smaller` : '~1.0×';
});

function openLightbox(src: string, caption: string) {
  lightbox.value = { src: withBase(src), caption };
}

function closeLightbox() {
  lightbox.value = null;
}
</script>

<template>
  <div v-if="active" class="vp-gallery">
    <!-- Top bar: fixture pills + view mode switch -->
    <div class="vp-toolbar">
      <div class="vp-cases" role="tablist" aria-label="Visual parity fixtures">
        <button
          v-for="c in cases"
          :key="c.id"
          type="button"
          role="tab"
          :aria-selected="c.id === active.id"
          :class="{ on: c.id === active.id }"
          @click="activeId = c.id"
        >
          <span>{{ c.shortTitle }}</span>
          <span class="vp-match-chip">{{ c.pixelMatchPct.toFixed(1) }}%</span>
        </button>
      </div>

      <div class="vp-views" role="tablist" aria-label="Comparison mode">
        <button
          type="button"
          :class="{ on: viewMode === 'side-by-side' }"
          @click="viewMode = 'side-by-side'"
        >
          Side-by-Side
        </button>
        <button
          type="button"
          :class="{ on: viewMode === 'slider' }"
          @click="viewMode = 'slider'"
        >
          1:1 Slider
        </button>
        <button
          type="button"
          :class="{ on: viewMode === 'diff' }"
          @click="viewMode = 'diff'"
        >
          Diff Heatmap
        </button>
      </div>
    </div>

    <!-- Active case summary & measured metrics -->
    <div class="vp-meta-bar">
      <div class="vp-case-info">
        <h3>{{ active.title }}</h3>
        <p>{{ active.description }}</p>
      </div>
      <div class="vp-stats">
        <div class="vp-stat">
          <span class="vp-stat-lbl">Pixel Match</span>
          <strong class="vp-stat-val pass">{{ active.pixelMatchPct.toFixed(2) }}%</strong>
          <span class="vp-stat-sub">SSIM {{ active.ssim.toFixed(4) }}</span>
        </div>
        <div class="vp-stat">
          <span class="vp-stat-lbl">{{ kind === 'pdf' ? 'printToPDF' : 'Screenshot' }}</span>
          <strong class="vp-stat-val brand">{{ active.pyroMs.toFixed(2) }} ms</strong>
          <span class="vp-stat-sub">vs {{ active.chromeMs.toFixed(2) }} ms Chrome ({{ speedup }})</span>
        </div>
        <div v-if="kind === 'pdf'" class="vp-stat">
          <span class="vp-stat-lbl">PDF Output</span>
          <strong class="vp-stat-val pass">{{ active.pyroSizeKb.toFixed(1) }} KB</strong>
          <span class="vp-stat-sub">
            vs {{ active.chromeSizeKb.toFixed(1) }} KB Chrome ({{ sizeRatio }}) · {{ active.pyroPages }}/{{ active.chromePages }} pages
          </span>
        </div>
        <div v-else class="vp-stat">
          <span class="vp-stat-lbl">Viewport</span>
          <strong class="vp-stat-val">{{ active.width }}×{{ active.height }}</strong>
          <span class="vp-stat-sub">DPR 1 · MAD {{ active.mad.toFixed(2) }}/255</span>
        </div>
      </div>
    </div>

    <!-- Mode 1: Side-by-Side -->
    <div v-if="viewMode === 'side-by-side'" class="vp-side-grid" :class="{ pdf: kind === 'pdf' }">
      <figure class="vp-frame">
        <figcaption class="vp-frame-head">
          <span class="vp-engine-tag pyro">Pyro</span>
          <span class="vp-frame-meta">
            {{ active.pyroMs.toFixed(2) }} ms
            <template v-if="kind === 'pdf'"> · {{ active.pyroSizeKb.toFixed(1) }} KB</template>
          </span>
        </figcaption>
        <div class="vp-img-wrap" @click="openLightbox(active.pyroImg, `${active.title} — Pyro`)">
          <img :src="withBase(active.pyroImg)" :alt="`${active.title} rendered by Pyro`" loading="lazy" />
        </div>
      </figure>

      <figure class="vp-frame">
        <figcaption class="vp-frame-head">
          <span class="vp-engine-tag chrome">Chrome</span>
          <span class="vp-frame-meta">
            {{ active.chromeMs.toFixed(2) }} ms
            <template v-if="kind === 'pdf'"> · {{ active.chromeSizeKb.toFixed(1) }} KB</template>
          </span>
        </figcaption>
        <div class="vp-img-wrap" @click="openLightbox(active.chromeImg, `${active.title} — Chrome`)">
          <img :src="withBase(active.chromeImg)" :alt="`${active.title} rendered by Chrome`" loading="lazy" />
        </div>
      </figure>
    </div>

    <!-- Mode 2: Interactive 1:1 Slider -->
    <div v-else-if="viewMode === 'slider'" class="vp-slider-shell" :class="{ pdf: kind === 'pdf' }">
      <div class="vp-slider-stage">
        <img
          class="vp-slider-base"
          :src="withBase(active.chromeImg)"
          :alt="`${active.title} rendered by Chrome`"
        />
        <div
          class="vp-slider-overlay"
          :style="{ clipPath: `inset(0 ${100 - sliderPos}% 0 0)` }"
        >
          <img
            :src="withBase(active.pyroImg)"
            :alt="`${active.title} rendered by Pyro`"
          />
        </div>
        <div class="vp-slider-divider" :style="{ left: `${sliderPos}%` }">
          <span class="vp-slider-knob" aria-hidden="true">⇄</span>
        </div>
        <span class="vp-corner-badge left pyro">Pyro ({{ active.pyroMs.toFixed(2) }} ms)</span>
        <span class="vp-corner-badge right chrome">Chrome ({{ active.chromeMs.toFixed(2) }} ms)</span>
        <input
          v-model.number="sliderPos"
          class="vp-slider-range"
          type="range"
          min="0"
          max="100"
          step="0.5"
          aria-label="Drag to compare Pyro on the left with Chrome on the right"
        />
      </div>
      <div class="vp-slider-hint">
        Drag across the image to compare Pyro (left) and Chrome (right) pixel-for-pixel at 1:1 scale.
      </div>
    </div>

    <!-- Mode 3: Diff Heatmap (3-up: Pyro · Chrome · Heatmap) -->
    <div v-else class="vp-diff-grid" :class="{ pdf: kind === 'pdf' }">
      <figure class="vp-frame">
        <figcaption class="vp-frame-head">
          <span class="vp-engine-tag pyro">Pyro</span>
          <span class="vp-frame-meta">{{ active.pyroMs.toFixed(2) }} ms</span>
        </figcaption>
        <div class="vp-img-wrap" @click="openLightbox(active.pyroImg, `${active.title} — Pyro`)">
          <img :src="withBase(active.pyroImg)" :alt="`${active.title} rendered by Pyro`" loading="lazy" />
        </div>
      </figure>

      <figure class="vp-frame">
        <figcaption class="vp-frame-head">
          <span class="vp-engine-tag chrome">Chrome</span>
          <span class="vp-frame-meta">{{ active.chromeMs.toFixed(2) }} ms</span>
        </figcaption>
        <div class="vp-img-wrap" @click="openLightbox(active.chromeImg, `${active.title} — Chrome`)">
          <img :src="withBase(active.chromeImg)" :alt="`${active.title} rendered by Chrome`" loading="lazy" />
        </div>
      </figure>

      <figure class="vp-frame">
        <figcaption class="vp-frame-head">
          <span class="vp-engine-tag diff">Pixel Diff</span>
          <span class="vp-frame-meta">MAD {{ active.mad.toFixed(2) }}/255</span>
        </figcaption>
        <div class="vp-img-wrap" @click="openLightbox(active.diffImg, `${active.title} — Pixel Diff Heatmap`)">
          <img :src="withBase(active.diffImg)" :alt="`${active.title} pixel diff heatmap`" loading="lazy" />
        </div>
      </figure>
    </div>

    <!-- Lightbox modal -->
    <Teleport to="body">
      <div v-if="lightbox" class="vp-lightbox" role="dialog" aria-modal="true" @click="closeLightbox">
        <div class="vp-lightbox-inner" @click.stop>
          <div class="vp-lightbox-head">
            <span>{{ lightbox.caption }}</span>
            <button type="button" class="vp-lightbox-close" @click="closeLightbox">Close ✕</button>
          </div>
          <img :src="lightbox.src" :alt="lightbox.caption" />
        </div>
      </div>
    </Teleport>
  </div>
</template>

<style scoped>
.vp-gallery {
  display: flex;
  flex-direction: column;
  gap: 1rem;
}

.vp-toolbar {
  display: flex;
  flex-wrap: wrap;
  justify-content: space-between;
  align-items: center;
  gap: 10px;
}

.vp-cases {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}

.vp-cases button {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 6px 11px;
  border-radius: 8px;
  border: 1px solid var(--vp-c-divider);
  background: var(--vp-c-bg);
  color: var(--vp-c-text-2);
  font-size: 0.82rem;
  font-weight: 600;
  cursor: pointer;
}

.vp-cases button:hover {
  border-color: var(--vp-c-brand-1);
  color: var(--vp-c-text-1);
}

.vp-cases button.on {
  border-color: var(--vp-c-brand-1);
  background: var(--vp-c-brand-soft);
  color: var(--vp-c-brand-1);
}

.vp-match-chip {
  font-size: 0.72rem;
  font-family: var(--vp-font-family-mono);
  padding: 1px 6px;
  border-radius: 999px;
  background: rgba(26, 127, 55, 0.12);
  color: var(--pass, #1a7f37);
}

.vp-views {
  display: inline-flex;
  gap: 3px;
  padding: 3px;
  border-radius: 8px;
  border: 1px solid var(--vp-c-divider);
  background: var(--vp-c-bg);
}

.vp-views button {
  border: none;
  border-radius: 6px;
  padding: 5px 10px;
  font-size: 0.8rem;
  font-weight: 600;
  color: var(--vp-c-text-2);
  background: transparent;
  cursor: pointer;
}

.vp-views button.on {
  background: var(--vp-c-brand-1);
  color: #fff;
}

.vp-meta-bar {
  display: flex;
  flex-wrap: wrap;
  justify-content: space-between;
  align-items: center;
  gap: 12px;
  padding: 12px 14px;
  border-radius: 10px;
  border: 1px solid var(--vp-c-divider);
  background: var(--vp-c-bg);
}

.vp-case-info h3 {
  margin: 0 !important;
  font-size: 0.98rem !important;
  border: none !important;
  padding: 0 !important;
}

.vp-case-info p {
  margin: 3px 0 0;
  font-size: 0.8rem;
  color: var(--vp-c-text-2);
}

.vp-stats {
  display: flex;
  flex-wrap: wrap;
  gap: 16px;
}

.vp-stat {
  display: flex;
  flex-direction: column;
  min-width: 110px;
}

.vp-stat-lbl {
  font-size: 0.7rem;
  text-transform: uppercase;
  letter-spacing: 0.04em;
  color: var(--vp-c-text-3);
}

.vp-stat-val {
  font-size: 1.02rem;
  font-family: var(--vp-font-family-mono);
  line-height: 1.25;
}

.vp-stat-val.pass {
  color: var(--pass, #1a7f37);
}

.vp-stat-val.brand {
  color: var(--vp-c-brand-1);
}

.vp-stat-sub {
  font-size: 0.73rem;
  color: var(--vp-c-text-2);
}

.vp-side-grid {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 12px;
}

.vp-diff-grid {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 12px;
}

@media (max-width: 820px) {
  .vp-side-grid,
  .vp-diff-grid {
    grid-template-columns: 1fr;
  }
}

.vp-frame {
  margin: 0;
  border: 1px solid var(--vp-c-divider);
  border-radius: 10px;
  overflow: hidden;
  background: var(--vp-c-bg);
  display: flex;
  flex-direction: column;
}

.vp-frame-head {
  display: flex;
  justify-content: space-between;
  align-items: center;
  padding: 7px 11px;
  border-bottom: 1px solid var(--vp-c-divider);
  background: var(--vp-c-bg-soft);
  font-size: 0.78rem;
}

.vp-engine-tag {
  font-weight: 700;
  padding: 2px 8px;
  border-radius: 999px;
  font-size: 0.72rem;
}

.vp-engine-tag.pyro {
  background: var(--vp-c-brand-soft);
  color: var(--vp-c-brand-1);
}

.vp-engine-tag.chrome {
  background: var(--vp-c-default-soft);
  color: var(--vp-c-text-1);
}

.vp-engine-tag.diff {
  background: rgba(154, 103, 0, 0.14);
  color: var(--warn, #9a6700);
}

.vp-frame-meta {
  font-family: var(--vp-font-family-mono);
  color: var(--vp-c-text-2);
  font-size: 0.75rem;
}

.vp-img-wrap {
  background: #f1f5f9;
  cursor: zoom-in;
  display: flex;
  align-items: center;
  justify-content: center;
}

.vp-img-wrap img {
  display: block;
  width: 100%;
  height: auto;
}

.vp-side-grid.pdf .vp-img-wrap img,
.vp-diff-grid.pdf .vp-img-wrap img {
  max-height: 760px;
  width: auto;
  max-width: 100%;
  object-fit: contain;
}

.vp-slider-shell {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 8px;
}

.vp-slider-stage {
  position: relative;
  width: 100%;
  max-width: 1040px;
  border-radius: 10px;
  overflow: hidden;
  border: 1px solid var(--vp-c-divider);
  background: #ffffff;
  user-select: none;
}

.vp-slider-shell.pdf .vp-slider-stage {
  max-width: 620px;
}

.vp-slider-base,
.vp-slider-overlay img {
  display: block;
  width: 100%;
  height: auto;
  pointer-events: none;
}

.vp-slider-overlay {
  position: absolute;
  inset: 0;
  pointer-events: none;
}

.vp-slider-divider {
  position: absolute;
  top: 0;
  bottom: 0;
  width: 2px;
  background: var(--vp-c-brand-1);
  transform: translateX(-1px);
  pointer-events: none;
  box-shadow: 0 0 8px rgba(0, 0, 0, 0.35);
}

.vp-slider-knob {
  position: absolute;
  top: 50%;
  left: 50%;
  transform: translate(-50%, -50%);
  width: 34px;
  height: 34px;
  border-radius: 50%;
  background: var(--vp-c-brand-1);
  color: #fff;
  display: flex;
  align-items: center;
  justify-content: center;
  font-size: 0.9rem;
  font-weight: 700;
  box-shadow: 0 2px 10px rgba(0, 0, 0, 0.35);
}

.vp-corner-badge {
  position: absolute;
  top: 10px;
  padding: 4px 10px;
  border-radius: 999px;
  font-size: 0.74rem;
  font-weight: 700;
  font-family: var(--vp-font-family-mono);
  pointer-events: none;
  box-shadow: 0 2px 8px rgba(0, 0, 0, 0.25);
}

.vp-corner-badge.left {
  left: 10px;
  background: var(--vp-c-brand-1);
  color: #fff;
}

.vp-corner-badge.right {
  right: 10px;
  background: rgba(15, 23, 42, 0.85);
  color: #fff;
}

.vp-slider-range {
  position: absolute;
  inset: 0;
  width: 100%;
  height: 100%;
  margin: 0;
  opacity: 0;
  cursor: ew-resize;
}

.vp-slider-hint {
  font-size: 0.78rem;
  color: var(--vp-c-text-2);
}

.vp-lightbox {
  position: fixed;
  inset: 0;
  z-index: 9999;
  background: rgba(15, 23, 42, 0.82);
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 24px;
}

.vp-lightbox-inner {
  max-width: 95vw;
  max-height: 92vh;
  background: var(--vp-c-bg);
  border-radius: 12px;
  overflow: hidden;
  display: flex;
  flex-direction: column;
  box-shadow: 0 24px 64px rgba(0, 0, 0, 0.45);
}

.vp-lightbox-head {
  display: flex;
  justify-content: space-between;
  align-items: center;
  gap: 16px;
  padding: 10px 14px;
  border-bottom: 1px solid var(--vp-c-divider);
  font-size: 0.85rem;
  font-weight: 600;
}

.vp-lightbox-close {
  border: 1px solid var(--vp-c-divider);
  border-radius: 6px;
  background: var(--vp-c-bg-soft);
  color: var(--vp-c-text-1);
  padding: 4px 10px;
  font-size: 0.78rem;
  cursor: pointer;
}

.vp-lightbox-inner img {
  display: block;
  max-width: 92vw;
  max-height: calc(92vh - 48px);
  width: auto;
  height: auto;
  object-fit: contain;
  background: #fff;
}
</style>
