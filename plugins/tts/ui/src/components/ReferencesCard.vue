<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import { t, type Locale } from '../i18n/index.ts';
import type { VoiceReference } from '../types.ts';
import type { useTts } from '../use-tts.ts';
import TrimSlider from '@tiktools/plugin-ui/vue/TrimSlider.vue';

const props = defineProps<{
  locale: Locale;
  references: VoiceReference[];
  store: ReturnType<typeof useTts>;
}>();

const name = ref('');
const source = ref('');
const transcript = ref('');
const language = ref('');
const startSeconds = ref(0);
const durationSeconds = ref(30);
const sourceDuration = ref(0);
const probing = ref(false);
let probeTimer: ReturnType<typeof setTimeout> | undefined;

/// Probe the real duration of the chosen audio so the trim slider scales to
/// the actual file instead of a blind 0-30s window. Debounced because the
/// source field is free text; failures just keep the default window.
async function probeSource(): Promise<void> {
  const value = source.value.trim();
  if (!value) {
    sourceDuration.value = 0;
    return;
  }
  probing.value = true;
  try {
    const config: Record<string, unknown> = {};
    if (/^https?:\/\//i.test(value)) config.url = value;
    else config.path = value;
    const outcome = await props.store.execute('tts.audio-probe', config);
    const result = outcome.result as Record<string, unknown> | undefined;
    if (result && typeof result.duration === 'number' && result.duration > 0) {
      sourceDuration.value = Math.min(result.duration, 600);
      const window = Math.min(30, sourceDuration.value);
      if (durationSeconds.value > window || startSeconds.value + durationSeconds.value > sourceDuration.value) {
        startSeconds.value = 0;
        durationSeconds.value = window;
      }
    }
  } catch {
    sourceDuration.value = 0;
  } finally {
    probing.value = false;
  }
}

watch(source, () => {
  feedback.value = null;
  clearTimeout(probeTimer);
  probeTimer = setTimeout(() => void probeSource(), 500);
});
watch([language, name], () => {
  feedback.value = null;
});

/// Effective slider window: the real audio length when probed, otherwise the
/// 30s reference cap the backend enforces anyway.
const sliderMax = computed(() => {
  if (sourceDuration.value > 0) return Math.max(0.1, Math.min(600, sourceDuration.value));
  return 30;
});
const transcribing = ref(false);
// Mirrors reverb::LANGUAGES in the backend; empty means auto-detect via ASR.
const REFERENCE_LANGUAGES = ['de', 'en', 'es', 'fr', 'it', 'pl', 'pt'];
const asrReady = computed(() => props.store.asr.value?.preparation.status === 'ready');
const uploading = ref(false);
const picking = ref(false);
const testingId = ref('');
const deletingId = ref('');
const feedback = ref<{ ok: boolean; message: string } | null>(null);

const canUpload = computed(
  () => !uploading.value && name.value.trim().length > 0 && source.value.trim().length > 0,
);

function failureMessage(failure: unknown): string {
  return failure instanceof Error ? failure.message : String(failure);
}

/// The native picker is the consent boundary: the plugin only ever receives
/// the path the user explicitly chose, then reads it locally (trusted
/// process plugin), so bytes never travel through the broker.
async function pickFile() {
  if (picking.value) return;
  picking.value = true;
  feedback.value = null;
  try {
    const selection = await props.store.broker.pickMedia({
      mode: 'file',
      kind: 'audio',
      title: 'Voice reference audio',
      extensions: ['wav', 'mp3', 'ogg', 'flac', 'm4a', 'aac', 'opus', 'webm', 'mp4'],
    });
    if (selection && selection.type === 'file') {
      source.value = selection.file.path;
    }
  } catch (failure) {
    feedback.value = {
      ok: false,
      message: `${t(props.locale, 'referencesPickerUnavailable')} (${failureMessage(failure)})`,
    };
  } finally {
    picking.value = false;
  }
}

/// Transcribe the chosen audio with the local ASR and fill the transcript
/// and language fields for review before uploading. Uses the same
/// reference-prepare action the upload relies on, so what you see is what
/// the clone will use.
async function transcribe() {
  if (transcribing.value || !source.value.trim()) return;
  transcribing.value = true;
  feedback.value = null;
  try {
    const config: Record<string, unknown> = {};
    const value = source.value.trim();
    if (/^https?:\/\//i.test(value)) config.url = value;
    else config.path = value;
    if (language.value.trim()) config.language = language.value.trim();
    const outcome = await props.store.execute('tts.reference-prepare', config);
    const result = outcome.result as Record<string, unknown> | undefined;
    if (result && typeof result.referenceTranscript === 'string') {
      transcript.value = result.referenceTranscript;
      if (typeof result.language === 'string') language.value = result.language;
      feedback.value = { ok: true, message: result.referenceTranscript.slice(0, 120) };
    }
  } catch (failure) {
    feedback.value = { ok: false, message: failureMessage(failure) };
  } finally {
    transcribing.value = false;
  }
}

async function upload() {
  feedback.value = null;
  if (!name.value.trim()) {
    feedback.value = { ok: false, message: t(props.locale, 'referencesNeedName') };
    return;
  }
  if (!source.value.trim()) {
    feedback.value = { ok: false, message: t(props.locale, 'referencesNeedFile') };
    return;
  }
  uploading.value = true;
  try {
    const config: Record<string, unknown> = { name: name.value.trim() };
    const value = source.value.trim();
    if (/^https?:\/\//i.test(value)) config.url = value;
    else config.path = value;
    if (transcript.value.trim()) config.transcript = transcript.value.trim();
    if (language.value.trim()) config.language = language.value.trim();
    config.startSeconds = String(startSeconds.value);
    config.durationSeconds = String(durationSeconds.value);
    const outcome = await props.store.uploadReference(config);
    feedback.value = { ok: true, message: outcome.summary };
    name.value = '';
    source.value = '';
    transcript.value = '';
    durationSeconds.value = 30;
    startSeconds.value = 0;
  } catch (failure) {
    feedback.value = { ok: false, message: failureMessage(failure) };
  } finally {
    uploading.value = false;
  }
}

async function remove(item: VoiceReference) {
  if (deletingId.value) return;
  if (!window.confirm(t(props.locale, 'referencesDeleteConfirm', { name: item.name }))) return;
  deletingId.value = item.id;
  feedback.value = null;
  try {
    await props.store.deleteReference(item.id);
  } catch (failure) {
    feedback.value = { ok: false, message: failureMessage(failure) };
  } finally {
    deletingId.value = '';
  }
}

async function test(item: VoiceReference) {
  if (testingId.value) return;
  testingId.value = item.id;
  feedback.value = null;
  try {
    const outcome = await props.store.speak({
      text: `Hello, this is ${item.name}.`,
      reference: item.id,
      provider: 'reverb-tts',
    });
    feedback.value = { ok: true, message: outcome.summary };
  } catch (failure) {
    feedback.value = { ok: false, message: failureMessage(failure) };
  } finally {
    testingId.value = '';
  }
}
</script>

<template>
  <section class="card" data-tour="references" :aria-label="t(locale, 'referencesTitle')">
    <div class="card__head">
      <h2>{{ t(locale, 'referencesTitle') }}</h2>
      <span class="badge">{{ t(locale, 'referencesCount', { count: references.length }) }}</span>
    </div>

    <div v-if="references.length" class="reference-list">
      <div v-for="item in references" :key="item.id" class="reference">
        <div class="reference__meta">
          <div class="reference__name">
            {{ item.name }}
            <span class="muted">· {{ item.language || '—' }} · {{ t(locale, 'referencesDuration', { seconds: item.duration.toFixed(1) }) }}</span>
          </div>
          <div class="reference__sub" :title="item.transcript">{{ item.transcript || item.id }}</div>
        </div>
        <div class="reference__actions">
          <button class="small" :disabled="testingId !== ''" @click="test(item)">
            {{ t(locale, 'referencesTest') }}
          </button>
          <button class="small danger" :disabled="deletingId !== ''" @click="remove(item)">
            {{ t(locale, 'referencesDelete') }}
          </button>
        </div>
      </div>
    </div>
    <p v-else class="card__hint">{{ t(locale, 'referencesEmpty') }}</p>

    <div class="row">
      <div class="field">
        <label for="ref-name">{{ t(locale, 'referencesName') }}</label>
        <input id="ref-name" v-model="name" type="text" :placeholder="t(locale, 'referencesNamePlaceholder')" maxlength="64" />
      </div>
      <div class="field" style="flex: 2">
        <label for="ref-source">{{ t(locale, 'referencesFile') }}</label>
        <input id="ref-source" v-model="source" type="text" :placeholder="t(locale, 'referencesPathPlaceholder')" />
      </div>
      <button data-tour="ref-pick" :disabled="picking" @click="pickFile">
        {{ picking ? t(locale, 'referencesPicking') : t(locale, 'referencesPick') }}
      </button>
    </div>

    <div class="row">
      <div class="field" style="flex: 2">
        <label for="ref-transcript">{{ t(locale, 'referencesTranscript') }}</label>
        <input id="ref-transcript" v-model="transcript" type="text" :placeholder="t(locale, 'referencesTranscriptPlaceholder')" />
      </div>
      <div class="field field--narrow">
        <label for="ref-language">{{ t(locale, 'referencesLanguage') }}</label>
        <select id="ref-language" v-model="language">
          <option value="">{{ t(locale, 'referencesLanguagePlaceholder') }}</option>
          <option v-for="item in REFERENCE_LANGUAGES" :key="item" :value="item">{{ item }}</option>
        </select>
      </div>
      <button
        type="button"
        data-tour="ref-auto"
        :disabled="!asrReady || transcribing || !source.trim()"
        :title="t(locale, 'referencesAutoHint')"
        @click="transcribe"
      >
        {{ transcribing ? t(locale, 'referencesAutoRunning') : t(locale, 'referencesAuto') }}
      </button>
    </div>

    <div class="row">
      <div class="field" style="flex: 3">
        <label>
          {{ t(locale, 'referencesTrimStart') }} / {{ t(locale, 'referencesTrimDuration') }}
          <span v-if="sourceDuration > 0" class="trim__total">/ {{ sourceDuration.toFixed(1) }}s</span>
          <span v-else-if="probing" class="trim__total">…</span>
        </label>
        <TrimSlider v-model:start="startSeconds" v-model:duration="durationSeconds" :max="sliderMax" />
      </div>
      <button class="primary" data-tour="ref-upload" :disabled="!canUpload" @click="upload">
        {{ uploading ? t(locale, 'referencesUploading') : t(locale, 'referencesUpload') }}
      </button>
    </div>

    <p v-if="feedback" :class="feedback.ok ? 'ok-text' : 'error-text'" role="status">{{ feedback.message }}</p>
  </section>
</template>
