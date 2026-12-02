<script setup lang="ts">
import { onMounted, ref } from 'vue';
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

onMounted(async () => {
  try {
    locale.value = toLocale(await store.broker.getLocale());
  } catch {
    // Locale is cosmetic; English fallback is fine when the bridge is absent.
  }
  store.start();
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
