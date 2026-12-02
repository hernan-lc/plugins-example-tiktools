<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref } from 'vue';
import { t, toLocale, type Locale } from './i18n/index.ts';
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
</script>

<template>
  <main class="page">
    <header class="page__head">
      <h1>{{ t(locale, 'appTitle') }}</h1>
      <p>{{ t(locale, 'appLead') }}</p>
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
