<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref } from 'vue';
import { t, toLocale, type Locale } from './i18n/index.ts';
import { startTour, type TourStep } from './tour.ts';
import { icon } from './icons.ts';
import { useTts } from './use-tts.ts';
import EngineCard from './components/EngineCard.vue';
import TesterCard from './components/TesterCard.vue';
import ReferencesCard from './components/ReferencesCard.vue';
import PlaybackCard from './components/PlaybackCard.vue';
import DoctorCard from './components/DoctorCard.vue';

/**
 * Local TTS plugin UI root, organized as a wizard by frequency of use:
 * the Voice tab is daily use, References is occasional, Engine is setup
 * you visit once. Doctor diagnostics live in a modal instead of a permanent
 * card. Runs inside the isolated plugin WebView or the sandboxed dev iframe:
 * it reaches the host only through the broker.
 */
const store = useTts();
const { engine, asr, references, liveProgress, bootError, busy } = store;
const locale = ref<Locale>('en');
const tab = ref<'voice' | 'references' | 'engine'>('voice');
const doctorOpen = ref(false);
let unwatchLocale: (() => void) | undefined;
let unwatchTheme: (() => void) | undefined;

const engineReady = computed(() => engine.value?.ready === true);
const engineBadge = computed(() => {
  const status = engine.value?.preparation.status;
  if (engineReady.value) return { cls: 'badge badge--ready', key: 'engineReady' };
  if (status === 'downloading' || status === 'loading') return { cls: 'badge badge--busy', key: status === 'downloading' ? 'engineDownloading' : 'engineLoading' };
  if (status === 'failed') return { cls: 'badge badge--failed', key: 'engineFailed' };
  return { cls: 'badge', key: 'engineIdle' };
});

onMounted(() => {
  // Reactive host following: the watcher delivers the current locale once
  // and again on every host language switch, so this page re-renders in the
  // new language without a reload. Theme rides the same channel.
  unwatchLocale = store.broker.watchLocale((host) => {
    locale.value = toLocale(host);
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

function openTour(): void {
  const steps: TourStep[] = [
    { selector: '[data-tour="tester"]', title: t(locale.value, 'tourTesterTitle'), body: t(locale.value, 'tourTesterBody'), prepare: () => { tab.value = 'voice'; } },
    { selector: '[data-tour="playback"]', title: t(locale.value, 'tourPlaybackTitle'), body: t(locale.value, 'tourPlaybackBody'), prepare: () => { tab.value = 'voice'; } },
    { selector: '[data-tour="references"]', title: t(locale.value, 'tourRefsTitle'), body: t(locale.value, 'tourRefsBody'), prepare: () => { tab.value = 'references'; } },
    { selector: '[data-tour="engine"]', title: t(locale.value, 'tourEngineTitle'), body: t(locale.value, 'tourEngineBody'), prepare: () => { tab.value = 'engine'; } },
    { selector: '[data-tour="asr"]', title: t(locale.value, 'tourAsrTitle'), body: t(locale.value, 'tourAsrBody'), prepare: () => { tab.value = 'engine'; } },
  ];
  startTour(steps, {
    next: t(locale.value, 'tourNext'),
    back: t(locale.value, 'tourBack'),
    done: t(locale.value, 'tourDone'),
    skip: t(locale.value, 'tourSkip'),
  });
}
</script>

<template>
  <main class="page">
    <header class="page__head">
      <h1>{{ t(locale, 'appTitle') }}</h1>
      <span :class="engineBadge.cls" role="status">{{ t(locale, engineBadge.key) }}</span>
      <div class="page__actions">
        <button class="page__guide" type="button" @click="doctorOpen = true">
          <span class="btn-icon" v-html="stethoscopeIcon" />{{ t(locale, 'doctorOpen') }}
        </button>
        <button class="page__guide" type="button" @click="openTour">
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

    <template v-if="tab === 'voice'">
      <div v-if="!engineReady && engine" class="notice">
        {{ t(locale, 'voiceNeedsEngine') }}
        <button type="button" @click="tab = 'engine'">{{ t(locale, 'goToEngine') }}</button>
      </div>
      <TesterCard
        :locale="locale"
        :engine="engine"
        :references="references"
        :store="store"
      />
      <PlaybackCard :locale="locale" :store="store" />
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
      :engine="engine"
      :asr="asr"
      :live-progress="liveProgress"
      :busy="busy"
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
