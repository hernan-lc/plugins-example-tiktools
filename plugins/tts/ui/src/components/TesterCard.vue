<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue';
import { t, type Locale } from '../i18n/index.ts';
import type { EngineStatus, VoiceReference } from '../types.ts';
import type { useTts } from '../use-tts.ts';
import LanguageSelect from './LanguageSelect.vue';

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
const playbackPending = ref(false);
const feedback = ref<{ ok: boolean; message: string } | null>(null);
const monitor = ref<HTMLCanvasElement | null>(null);

const MAX_CHARS = 500;
const isReverb = computed(() => props.store.provider.value === 'reverb-tts');
// Mirrors the backend constants: supertonic (engine.rs) and reverb (text.rs).
const SUPERTONIC_LANGUAGES = ['en', 'ko', 'ja', 'zh', 'es', 'pt', 'fr', 'de', 'it', 'ru', 'ar', 'hi', 'nl', 'pl', 'tr', 'vi'];
const REVERB_LANGUAGES = ['de', 'en', 'es', 'fr', 'it', 'pl', 'pt'];
const languages = computed(() => (isReverb.value ? REVERB_LANGUAGES : SUPERTONIC_LANGUAGES));
watch(isReverb, () => {
  if (!languages.value.includes(language.value)) language.value = 'en';
});
// Supertonic voices are a fixed bank (F1-F5, M1-M5), so the grid renders
// even before the engine finishes loading; the backend reports the same set.
const STATIC_SUPERTONIC = ['F1', 'F2', 'F3', 'F4', 'F5', 'M1', 'M2', 'M3', 'M4', 'M5'];
const voices = computed(() => {
  if (props.engine?.voices?.length) return props.engine.voices;
  return isReverb.value ? [] : STATIC_SUPERTONIC;
});
watch(voices, (items) => {
  if (items.length > 0 && !items.includes(voice.value)) voice.value = items[0] ?? 'F1';
});

const canSpeak = computed(() => props.engine?.ready === true && !speaking.value && text.value.trim().length > 0);
const charCount = computed(() => text.value.length);

function quickText(kind: 'en' | 'es' | 'telemetry'): void {
  const samples = {
    en: 'Hello! This is a local speech test.',
    es: '¡Hola! Esto es una prueba de voz local.',
    telemetry: 'CPU 42 percent, memory 68 percent, stream stable. All systems nominal.',
  };
  text.value = samples[kind];
}

/// Decorative synthesis monitor: deterministic bars so the panel reads like
/// the deck it is, tinted orange where the voice energy peaks.
function drawMonitor(): void {
  const element = monitor.value;
  if (!element) return;
  const rect = element.getBoundingClientRect();
  const ratio = window.devicePixelRatio || 1;
  element.width = Math.round(rect.width * ratio);
  element.height = Math.round(rect.height * ratio);
  const ctx = element.getContext('2d');
  if (!ctx) return;
  ctx.scale(ratio, ratio);
  const bars = 56;
  const barWidth = rect.width / bars;
  let seed = 42;
  const random = () => {
    seed = (seed * 16807) % 2147483647;
    return seed / 2147483647;
  };
  for (let index = 0; index < bars; index++) {
    const envelope = Math.sin((index / bars) * Math.PI);
    const amplitude = 0.15 + random() * 0.85 * envelope;
    const height = amplitude * (rect.height - 10);
    ctx.fillStyle = amplitude > 0.72 ? '#ff8c42' : 'rgba(34, 211, 238, 0.8)';
    ctx.fillRect(index * barWidth + barWidth * 0.2, (rect.height - height) / 2, Math.max(1, barWidth * 0.6), height);
  }
}

onMounted(drawMonitor);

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

async function control(action: 'audio-pause' | 'audio-resume' | 'audio-stop') {
  if (playbackPending.value) return;
  playbackPending.value = true;
  try {
    await props.store.playback(action);
  } catch {
    // Playback control is best-effort; the host queue state wins.
  } finally {
    playbackPending.value = false;
  }
}

function onTextKeydown(event: KeyboardEvent): void {
  if ((event.metaKey || event.ctrlKey) && event.key === 'Enter') {
    event.preventDefault();
    void speak();
  }
}
</script>

<template>
  <div class="tester-layout">
    <section class="panel" data-tour="tester" :aria-label="t(locale, 'testerTitle')">
      <header class="panel__head">
        <h2>{{ t(locale, 'testerTitle') }} <span class="muted">· {{ store.provider.value.toUpperCase() }}</span></h2>
        <span class="panel__tag">{{ charCount }} / {{ MAX_CHARS }} {{ t(locale, 'testerChars') }}</span>
      </header>

      <div class="monitor">
        <div class="monitor__head">
          <span><span class="dot dot--cyan" /> OSC // {{ t(locale, 'testerMonitor') }}</span>
          <span class="muted">24.0 kHz</span>
        </div>
        <canvas ref="monitor" class="monitor__canvas" :class="{ 'monitor__canvas--live': speaking }" />
        <div class="monitor__foot">
          <span>{{ t(locale, 'testerVoice').toUpperCase() }}: {{ isReverb ? 'CLONE' : voice }}</span>
          <span>{{ t(locale, 'testerLanguage').toUpperCase() }}: {{ language.toUpperCase() }}</span>
          <span>{{ t(locale, 'testerVolume').toUpperCase() }}: {{ Math.round(volume * 100) }}%</span>
        </div>
      </div>

      <div class="script-head">
        <span class="field-label">{{ t(locale, 'testerText') }}</span>
        <span class="quick-texts">
          <button class="chip chip--button" @click="quickText('en')">Test EN</button>
          <button class="chip chip--button" @click="quickText('es')">Prueba ES</button>
          <button class="chip chip--button" @click="quickText('telemetry')">{{ t(locale, 'testerTelemetry') }}</button>
        </span>
      </div>
      <textarea
        id="tester-text"
        v-model="text"
        class="input textarea"
        rows="4"
        :maxlength="MAX_CHARS"
        :placeholder="t(locale, 'testerTextPlaceholder')"
        @keydown="onTextKeydown"
      />

      <div class="speak-row">
        <span class="muted">{{ t(locale, 'testerShortcut') }}</span>
        <button class="btn-primary" data-tour="speak" :disabled="!canSpeak" @click="speak">
          ▶ {{ speaking ? t(locale, 'testerSpeaking') : t(locale, 'testerSpeak') }}
        </button>
      </div>
      <p v-if="!engine?.ready" class="panel__hint">{{ t(locale, 'testerNeedReady') }}</p>
      <p v-if="feedback" :class="feedback.ok ? 'ok-text' : 'error-text'" role="status">{{ feedback.message }}</p>
    </section>

    <div class="tester-side">
      <section class="panel">
        <header class="panel__head">
          <h3>{{ t(locale, 'testerVoiceBank') }}</h3>
          <span class="panel__tag">{{ isReverb ? 'CLONE' : '10 + CLONACIÓN' }}</span>
        </header>
        <template v-if="!isReverb">
          <label class="field-label" for="tester-voice-select">{{ t(locale, 'testerActiveVoice') }}</label>
          <select id="tester-voice-select" v-model="voice" class="input" :disabled="voices.length === 0">
            <option v-if="voices.length === 0" value="F1">F1</option>
            <option v-for="item in voices" :key="item" :value="item">{{ item }} - Supertonic</option>
          </select>
          <div class="voice-grid">
            <button
              v-for="item in voices"
              :key="item"
              class="voice-cell"
              :class="{ 'voice-cell--active': voice === item }"
              @click="voice = item"
            >{{ item }}</button>
          </div>
        </template>
        <template v-else>
          <label class="field-label" for="tester-reference">{{ t(locale, 'testerReference') }}</label>
          <select id="tester-reference" v-model="referenceId" class="input">
            <option value="">{{ t(locale, 'testerNoReference') }}</option>
            <option v-for="item in references" :key="item.id" :value="item.id">{{ item.name }}</option>
          </select>
        </template>
      </section>

      <section class="panel">
        <label class="field-label" for="tester-language">{{ t(locale, 'testerLanguage') }}</label>
        <LanguageSelect v-model="language" input-id="tester-language" :ids="languages" :locale="locale" class="input" />

        <label class="field-label" for="tester-volume">
          {{ t(locale, 'testerVolume') }} <span class="orange">{{ Math.round(volume * 100) }}%</span>
        </label>
        <input id="tester-volume" v-model.number="volume" class="volume" type="range" min="0" max="1" step="0.05" />

        <span class="field-label">{{ t(locale, 'testerOverlap') }}</span>
        <div class="segmented">
          <button
            v-for="mode in ['allow', 'restart', 'drop'] as const"
            :key="mode"
            class="segmented__option"
            :class="{ 'segmented__option--active': overlap === mode }"
            @click="overlap = mode"
          >{{ t(locale, mode === 'allow' ? 'testerOverlapAllow' : mode === 'restart' ? 'testerOverlapRestart' : 'testerOverlapDrop') }}</button>
        </div>
      </section>

      <section class="panel" data-tour="playback">
        <header class="panel__head">
          <h3>{{ t(locale, 'playbackTitle') }}</h3>
          <span class="panel__tag">{{ t(locale, 'playbackLocalQueue') }}</span>
        </header>
        <div class="playback-buttons">
          <button class="btn-ghost" :disabled="playbackPending" @click="control('audio-pause')">⏸ {{ t(locale, 'playbackPause') }}</button>
          <button class="btn-ghost" :disabled="playbackPending" @click="control('audio-resume')">⏵ {{ t(locale, 'playbackResume') }}</button>
          <button class="btn-ghost danger" :disabled="playbackPending" @click="control('audio-stop')">⏹ {{ t(locale, 'playbackStop') }}</button>
        </div>
      </section>
    </div>
  </div>
</template>
