<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref } from 'vue';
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
 * Local TTS plugin UI root. Runs inside the isolated plugin WebView (desktop)
 * or the sandboxed dev iframe: it reaches the host only through the broker,
 * never through the main window's privileged bridge. All plugin interaction
 * is action execution plus one `plugin.progress` subscription; there is no
 * server of any kind behind this plugin.
 */
const store = useTts();
const { engine, asr, references, liveProgress, bootError, busy } = store;
const locale = ref<Locale>('en');
let unwatchLocale: (() => void) | undefined;
let unwatchTheme: (() => void) | undefined;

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

function openTour(): void {
  const steps: TourStep[] = [
    { selector: '[data-tour="engine"]', title: t(locale.value, 'tourEngineTitle'), body: t(locale.value, 'tourEngineBody') },
    { selector: '[data-tour="asr"]', title: t(locale.value, 'tourAsrTitle'), body: t(locale.value, 'tourAsrBody') },
    { selector: '[data-tour="tester"]', title: t(locale.value, 'tourTesterTitle'), body: t(locale.value, 'tourTesterBody') },
    { selector: '[data-tour="references"]', title: t(locale.value, 'tourRefsTitle'), body: t(locale.value, 'tourRefsBody') },
    { selector: '[data-tour="playback"]', title: t(locale.value, 'tourPlaybackTitle'), body: t(locale.value, 'tourPlaybackBody') },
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
      <button class="page__guide" type="button" @click="openTour">
        <span class="btn-icon" v-html="guideIcon" />{{ t(locale, 'guideStart') }}
      </button>
    </header>

    <p v-if="store.transport === 'unavailable'" class="notice notice--error" role="alert">
      {{ t(locale, 'transportOffline') }}
    </p>
    <p v-else-if="bootError" class="notice notice--error" role="alert">
      {{ bootError }}
    </p>

    <EngineCard
      :locale="locale"
      :engine="engine"
      :asr="asr"
      :live-progress="liveProgress"
      :busy="busy"
      :store="store"
    />
    <TesterCard
      :locale="locale"
      :engine="engine"
      :references="references"
      :store="store"
    />
    <ReferencesCard :locale="locale" :references="references" :store="store" />
    <PlaybackCard :locale="locale" :store="store" />
    <DoctorCard :locale="locale" :store="store" />
  </main>
</template>
