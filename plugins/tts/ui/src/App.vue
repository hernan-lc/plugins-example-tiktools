<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref } from 'vue';
import { t, toLocale, type Locale } from './i18n/index.ts';
import { startTour, type TourStep } from '@tiktools/plugin-ui/tour';
import { icon } from '@tiktools/plugin-ui/icons';
import { useTts } from './use-tts.ts';
import EngineCard from './components/EngineCard.vue';
import TesterCard from './components/TesterCard.vue';
import ReferencesCard from './components/ReferencesCard.vue';
import DoctorCard from './components/DoctorCard.vue';

/**
 * Local TTS plugin UI root, organized as a wizard by frequency of use:
 * the Voice tab is daily use, References is occasional, Engine is setup
 * you visit once. Doctor diagnostics live in a modal instead of a permanent
 * card. Runs inside the isolated plugin WebView or the sandboxed dev iframe:
 * it reaches the host only through the broker.
 */
const store = useTts();
const { engine, references, bootError } = store;
const locale = ref<Locale>('en');
const tab = ref<'voice' | 'references' | 'engine'>('voice');
const doctorOpen = ref(false);
let unwatchLocale: (() => void) | undefined;
let unwatchTheme: (() => void) | undefined;

const engineReady = computed(() => engine.value?.ready === true);
const engineBadge = computed(() => {
  const status = engine.value?.preparation.status;
  if (engineReady.value) return { state: 'ready', key: 'engineReady' as const };
  if (status === 'downloading' || status === 'loading') return { state: 'downloading', key: (status === 'downloading' ? 'engineDownloading' : 'engineLoading') as 'engineDownloading' | 'engineLoading' };
  if (status === 'failed') return { state: 'failed', key: 'engineFailed' as const };
  return { state: 'idle', key: 'engineIdle' as const };
});

function announceGuides(): void {
  store.broker.announceGuides([
    {
      id: 'first-voice',
      title: t(locale.value, 'fv1t').replace(/^Step 1: |^Paso 1: |^Passo 1: |^Étape 1 : |^第1步:|^ステップ1:/, ''),
      description: t(locale.value, 'fv4b'),
      steps: 4,
    },
    {
      id: 'clone-voice',
      title: t(locale.value, 'tourRefsTitle'),
      description: t(locale.value, 'cv5b'),
      steps: 5,
    },
  ]);
}

onMounted(() => {
  // Catalog bridge: subscribe before announcing so a tour start requested
  // while the frame loads is never lost (the announce is the ready signal).
  store.broker.onTourStart((tourId) => {
    if (tourId === 'first-voice') firstVoiceTour();
    else if (tourId === 'clone-voice') cloneVoiceTour();
  });
  // Reactive host following: the watcher delivers the current locale once
  // and again on every host language switch, so this page re-renders in the
  // new language without a reload. Theme rides the same channel.
  unwatchLocale = store.broker.watchLocale((host) => {
    locale.value = toLocale(host);
    // The catalog stores copy, so it re-announces translated on every switch.
    announceGuides();
  });
  unwatchTheme = store.broker.watchTheme((theme) => {
    document.documentElement.dataset.theme = theme === 'light' ? 'light' : 'dark';
  });
  store.start();
});

onBeforeUnmount(() => {
  unwatchLocale?.();
  unwatchTheme?.();
});

const guideIcon = icon('guide');
const stethoscopeIcon = icon('stethoscope');

function labels() {
  return {
    next: t(locale.value, 'tourNext'),
    back: t(locale.value, 'tourBack'),
    done: t(locale.value, 'tourDone'),
    skip: t(locale.value, 'tourSkip'),
  };
}

/** "Your first voice": interactive — clicking Prepare and Speak advances the
 * tour, and the wait step completes when the engine reports ready. */
function firstVoiceTour(): void {
  const steps: TourStep[] = [
    {
      selector: '[data-tour="engine-prepare"]',
      title: t(locale.value, 'fv1t'),
      body: t(locale.value, 'fv1b'),
      interactive: true,
      prepare: () => { tab.value = 'engine'; },
    },
    {
      selector: '[data-tour="engine"]',
      title: t(locale.value, 'fv2t'),
      body: t(locale.value, 'fv2b'),
      advanceWhen: () => engine.value?.ready === true,
      prepare: () => { tab.value = 'engine'; },
    },
    {
      selector: '#tester-text',
      title: t(locale.value, 'fv3t'),
      body: t(locale.value, 'fv3b'),
      prepare: () => { tab.value = 'voice'; },
    },
    {
      selector: '[data-tour="speak"]',
      title: t(locale.value, 'fv4t'),
      body: t(locale.value, 'fv4b'),
      interactive: true,
      prepare: () => { tab.value = 'voice'; },
    },
  ];
  // Engine already prepared: skip straight to the tester steps.
  startTour(engine.value?.ready === true ? steps.slice(2) : steps, labels());
}

/** "Clone your voice": deep-dive through the reference upload flow. */
function cloneVoiceTour(): void {
  const steps: TourStep[] = [
    { selector: '[data-tour="ref-pick"]', title: t(locale.value, 'cv1t'), body: t(locale.value, 'cv1b'), prepare: () => { tab.value = 'references'; } },
    { selector: '#ref-transcript', title: t(locale.value, 'cv2t'), body: t(locale.value, 'cv2b'), prepare: () => { tab.value = 'references'; } },
    { selector: '#ref-start', title: t(locale.value, 'cv3t'), body: t(locale.value, 'cv3b'), prepare: () => { tab.value = 'references'; } },
    {
      selector: '[data-tour="ref-upload"]',
      title: t(locale.value, 'cv4t'),
      body: t(locale.value, 'cv4b'),
      interactive: true,
      prepare: () => { tab.value = 'references'; },
    },
    { selector: '[data-tour="tester"]', title: t(locale.value, 'cv5t'), body: t(locale.value, 'cv5b'), prepare: () => { tab.value = 'voice'; } },
  ];
  startTour(steps, labels());
}

/** The guide button is context-sensitive: each tab starts the tour that
 * teaches the workflow living in it. */
function openTour(): void {
  if (tab.value === 'references') cloneVoiceTour();
  else firstVoiceTour();
}
</script>

<template>
  <main class="page">
    <header class="page__head">
      <div class="page__brand">
        <span class="dot dot--red" />
        <h1>{{ t(locale, 'appTitle') }}</h1>
        <span class="panel__tag">OP-TTS // DECK</span>
        <span :class="['chip', `chip--${engineBadge.state}`]" role="status">{{ t(locale, engineBadge.key) }}</span>
      </div>
      <nav class="tabs" role="tablist">
        <button
          v-for="entry in (['voice', 'references', 'engine'] as const)"
          :key="entry"
          type="button"
          role="tab"
          :aria-selected="tab === entry"
          :class="['tabs__tab', { 'tabs__tab--active': tab === entry }]"
          @click="tab = entry"
        >
          {{ t(locale, entry === 'voice' ? 'tabVoice' : entry === 'references' ? 'tabReferences' : 'tabEngine') }}
        </button>
      </nav>
      <div class="page__actions">
        <button class="btn-ghost" type="button" @click="doctorOpen = true">
          <span class="btn-icon" v-html="stethoscopeIcon" />{{ t(locale, 'doctorOpen') }}
        </button>
        <button class="btn-ghost" type="button" @click="openTour">
          <span class="btn-icon" v-html="guideIcon" />{{ t(locale, 'guideStart') }}
        </button>
      </div>
    </header>

    <p v-if="store.transport === 'unavailable'" class="notice notice--error" role="alert">
      {{ t(locale, 'transportOffline') }}
    </p>
    <p v-else-if="bootError" class="notice notice--error" role="alert">
      {{ bootError }}
    </p>

    <template v-if="tab === 'voice'">
      <div v-if="!engineReady && engine" class="notice notice--warn">
        <span>⚡ {{ t(locale, 'voiceNeedsEngine') }}</span>
        <button class="btn-ghost" type="button" @click="tab = 'engine'">{{ t(locale, 'goToEngine') }} →</button>
      </div>
      <TesterCard
        :locale="locale"
        :engine="engine"
        :references="references"
        :store="store"
      />
    </template>

    <ReferencesCard
      v-if="tab === 'references'"
      :locale="locale"
      :references="references"
      :store="store"
    />

    <EngineCard
      v-if="tab === 'engine'"
      :locale="locale"
      :store="store"
    />

    <div v-if="doctorOpen" class="modal-overlay" @click.self="doctorOpen = false">
      <div class="modal" role="dialog" :aria-label="t(locale, 'doctorTitle')">
        <div class="modal__head">
          <h2>{{ t(locale, 'doctorTitle') }}</h2>
          <button type="button" @click="doctorOpen = false">{{ t(locale, 'modalClose') }}</button>
        </div>
        <DoctorCard :locale="locale" :store="store" />
      </div>
    </div>
  </main>
</template>
