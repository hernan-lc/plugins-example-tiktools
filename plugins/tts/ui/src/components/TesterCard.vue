<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import { t, type Locale } from '../i18n/index.ts';
import type { EngineStatus, VoiceReference } from '../types.ts';
import type { useTts } from '../use-tts.ts';

const props = defineProps<{
  locale: Locale;
  engine: EngineStatus | null;
  references: VoiceReference[];
  store: ReturnType<typeof useTts>;
}>();

const text = ref('Hello! This is a local speech test.');
const voice = ref('F1');
const referenceId = ref('');
const language = ref('en');
const volume = ref(1);
const overlap = ref<'allow' | 'restart' | 'drop'>('allow');
const speaking = ref(false);
const feedback = ref<{ ok: boolean; message: string } | null>(null);

const isReverb = computed(() => props.store.provider.value === 'reverb-tts');
// Mirrors the backend constants: supertonic (engine.rs) and reverb (text.rs).
// Selecting a provider-specific language is what the synthesis validates.
const SUPERTONIC_LANGUAGES = ['en', 'ko', 'ja', 'zh', 'es', 'pt', 'fr', 'de', 'it', 'ru', 'ar', 'hi', 'nl', 'pl', 'tr', 'vi'];
const REVERB_LANGUAGES = ['de', 'en', 'es', 'fr', 'it', 'pl', 'pt'];
const languages = computed(() => (isReverb.value ? REVERB_LANGUAGES : SUPERTONIC_LANGUAGES));
watch(isReverb, () => {
  if (!languages.value.includes(language.value)) language.value = 'en';
});
const voices = computed(() => props.engine?.voices ?? []);
watch(voices, (items) => {
  if (items.length > 0 && !items.includes(voice.value)) voice.value = items[0] ?? 'F1';
});

const canSpeak = computed(() => props.engine?.ready === true && !speaking.value && text.value.trim().length > 0);

async function speak() {
  if (!canSpeak.value) return;
  speaking.value = true;
  feedback.value = null;
  try {
    const config: Record<string, unknown> = {
      text: text.value,
      voice: voice.value,
      language: language.value,
      volume: String(volume.value),
      overlap: overlap.value,
    };
    if (isReverb.value && referenceId.value) config.reference = referenceId.value;
    const outcome = await props.store.speak(config);
    feedback.value = { ok: true, message: t(props.locale, 'testerResultOk', { summary: outcome.summary }) };
  } catch (failure) {
    feedback.value = {
      ok: false,
      message: t(props.locale, 'testerResultError', { error: failure instanceof Error ? failure.message : String(failure) }),
    };
  } finally {
    speaking.value = false;
  }
}
</script>

<template>
  <section class="card" data-tour="tester" :aria-label="t(locale, 'testerTitle')">
    <div class="card__head">
      <h2>{{ t(locale, 'testerTitle') }}</h2>
    </div>
    <p v-if="!engine?.ready" class="card__hint">{{ t(locale, 'testerNeedReady') }}</p>

    <div class="field">
      <label for="tester-text">{{ t(locale, 'testerText') }}</label>
      <textarea id="tester-text" v-model="text" :placeholder="t(locale, 'testerTextPlaceholder')" />
    </div>

    <div class="row">
      <div v-if="!isReverb" class="field">
        <label for="tester-voice">{{ t(locale, 'testerVoice') }}</label>
        <select id="tester-voice" v-model="voice" :disabled="voices.length === 0">
          <option v-if="voices.length === 0" value="F1">F1</option>
          <option v-for="item in voices" :key="item" :value="item">{{ item }}</option>
        </select>
      </div>
      <div v-if="isReverb" class="field">
        <label for="tester-reference">{{ t(locale, 'testerReference') }}</label>
        <select id="tester-reference" v-model="referenceId">
          <option value="">{{ t(locale, 'testerNoReference') }}</option>
          <option v-for="item in references" :key="item.id" :value="item.id">{{ item.name }}</option>
        </select>
      </div>
      <div class="field field--narrow">
        <label for="tester-language">{{ t(locale, 'testerLanguage') }}</label>
        <select id="tester-language" v-model="language">
          <option v-for="item in languages" :key="item" :value="item">{{ item }}</option>
        </select>
      </div>
      <div class="field field--narrow">
        <label for="tester-volume">{{ t(locale, 'testerVolume') }} {{ Math.round(volume * 100) }}%</label>
        <input id="tester-volume" v-model.number="volume" type="range" min="0" max="1" step="0.05" />
      </div>
      <div class="field">
        <label for="tester-overlap">{{ t(locale, 'testerOverlap') }}</label>
        <select id="tester-overlap" v-model="overlap">
          <option value="allow">{{ t(locale, 'testerOverlapAllow') }}</option>
          <option value="restart">{{ t(locale, 'testerOverlapRestart') }}</option>
          <option value="drop">{{ t(locale, 'testerOverlapDrop') }}</option>
        </select>
      </div>
      <button class="primary" data-tour="speak" :disabled="!canSpeak" @click="speak">
        {{ speaking ? t(locale, 'testerSpeaking') : t(locale, 'testerSpeak') }}
      </button>
    </div>

    <p v-if="feedback" :class="feedback.ok ? 'ok-text' : 'error-text'" role="status">{{ feedback.message }}</p>
  </section>
</template>
