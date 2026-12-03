<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import { t, type Locale } from '../i18n/index.ts';
import type { VoiceReference } from '../types.ts';
import type { useTts } from '../use-tts.ts';
import WaveformTrim from './WaveformTrim.vue';
import LanguageSelect from './LanguageSelect.vue';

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
const probedSource = ref('');
const probing = ref(false);
const peaks = ref<number[]>([]);
const dragDepth = ref(0);
const debugOpen = ref(false);
const debugJson = ref('');
const previewing = ref(false);
const previewUrl = ref('');
let previewAudio: HTMLAudioElement | undefined;
let probeTimer: ReturnType<typeof setTimeout> | undefined;
let probeSequence = 0;

/// Probe the real audio: one decode yields both the exact duration and the
/// waveform peaks the sampler draws. Debounced because the source field is
/// free text; failures keep the last good probe for the same path.
async function probeSource(): Promise<void> {
  const value = source.value.trim();
  const sequence = ++probeSequence;
  if (!value) {
    sourceDuration.value = 0;
    probedSource.value = '';
    peaks.value = [];
    debugJson.value = '';
    return;
  }
  probing.value = true;
  try {
    const config: Record<string, unknown> = {};
    if (/^https?:\/\//i.test(value)) config.url = value;
    else config.path = value;
    const outcome = await props.store.execute('tts.audio-waveform', config);
    const result = outcome.result as Record<string, unknown> | undefined;
    if (sequence !== probeSequence) return;
    debugJson.value = JSON.stringify(result ?? outcome, null, 2);
    if (result && typeof result.duration === 'number' && result.duration > 0) {
      sourceDuration.value = Math.min(result.duration, 600);
      probedSource.value = value;
      peaks.value = Array.isArray(result.peaks)
        ? result.peaks.filter((peak): peak is number => typeof peak === 'number')
        : [];
      const window = Math.min(30, sourceDuration.value);
      if (
        durationSeconds.value > window
        || startSeconds.value + durationSeconds.value > sourceDuration.value
      ) {
        startSeconds.value = 0;
        durationSeconds.value = window;
      }
    }
  } catch (failure) {
    if (sequence === probeSequence) {
      debugJson.value = JSON.stringify({ error: failureMessage(failure) }, null, 2);
      // Keep the last successful duration when the same path is still selected;
      // a transient busy failure must not snap the slider back to 30s.
      if (probedSource.value !== value) {
        sourceDuration.value = 0;
        peaks.value = [];
      }
    }
  } finally {
    if (sequence === probeSequence) probing.value = false;
  }
}

watch(source, () => {
  feedback.value = null;
  clearTimeout(probeTimer);
  probeTimer = setTimeout(() => void probeSource(), 250);
});
watch([language, name], () => {
  feedback.value = null;
});

const hasCurrentProbe = computed(
  () => sourceDuration.value > 0 && probedSource.value === source.value.trim(),
);
const sliderMax = computed(() => {
  if (hasCurrentProbe.value) return Math.max(0.1, Math.min(600, sourceDuration.value));
  return 30;
});
const endSeconds = computed(() => Math.min(sliderMax.value, startSeconds.value + durationSeconds.value));
const transcribing = ref(false);
// Mirrors reverb::LANGUAGES in the backend; empty means auto-detect via ASR.
const REFERENCE_LANGUAGES = ['de', 'en', 'es', 'fr', 'it', 'pl', 'pt'];
const uploading = ref(false);
const picking = ref(false);
const testingId = ref('');
const deletingId = ref('');
const feedback = ref<{ ok: boolean; message: string } | null>(null);

const canUpload = computed(
  () => !uploading.value && name.value.trim().length > 0 && source.value.trim().length > 0,
);
const sourceName = computed(() => {
  const value = source.value.trim();
  if (!value) return '';
  return value.split(/[\\/]/).pop() ?? value;
});
const dragging = computed(() => dragDepth.value > 0);

function failureMessage(failure: unknown): string {
  return failure instanceof Error ? failure.message : String(failure);
}

function clampNumber(value: number, min: number, max: number): number {
  if (!Number.isFinite(value)) return min;
  return Math.min(max, Math.max(min, value));
}

function normalizeTrim(): void {
  startSeconds.value = clampNumber(startSeconds.value, 0, sliderMax.value);
  const maxDuration = Math.min(30, Math.max(0.1, sliderMax.value - startSeconds.value));
  durationSeconds.value = clampNumber(durationSeconds.value, Math.min(2, maxDuration), maxDuration);
  startSeconds.value = Number(startSeconds.value.toFixed(1));
  durationSeconds.value = Number(durationSeconds.value.toFixed(1));
}

function applyPreset(seconds: number): void {
  durationSeconds.value = seconds;
  normalizeTrim();
}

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

function pathFromUri(uri: string): string {
  try {
    const url = new URL(uri);
    if (url.protocol !== 'file:') return '';
    const path = decodeURIComponent(url.pathname);
    return /^\/[A-Za-z]:\//.test(path) ? path.slice(1) : path;
  } catch {
    return '';
  }
}

function droppedPath(event: DragEvent, file: File): string {
  const candidate = file as File & { path?: unknown };
  if (typeof candidate.path === 'string' && candidate.path) return candidate.path;
  const uriList = event.dataTransfer?.getData('text/uri-list') ?? '';
  for (const line of uriList.split(/\r?\n/)) {
    const path = pathFromUri(line.trim());
    if (path) return path;
  }
  // Some GTK drag sources hand the webview a direct UNIX path as plain text.
  const plain = (event.dataTransfer?.getData('text/plain') ?? '').split(/\r?\n/)[0]?.trim() ?? '';
  return plain.startsWith('/') ? plain : '';
}

function onDrop(event: DragEvent): void {
  dragDepth.value = 0;
  const file = event.dataTransfer?.files?.[0];
  if (!file) return;
  const path = droppedPath(event, file);
  if (path) {
    source.value = path;
    feedback.value = null;
  } else {
    feedback.value = { ok: false, message: t(props.locale, 'referencesDropUnavailable') };
  }
}

function onDropzoneKeydown(event: KeyboardEvent): void {
  if (event.key !== 'Enter' && event.key !== ' ') return;
  event.preventDefault();
  void pickFile();
}

/// Play exactly the selected region: the backend decodes, trims and returns
/// the WAV, so what you hear is what the clone will contain.
async function preview() {
  if (previewing.value || !source.value.trim()) return;
  previewing.value = true;
  feedback.value = null;
  try {
    const config: Record<string, unknown> = {};
    const value = source.value.trim();
    if (/^https?:\/\//i.test(value)) config.url = value;
    else config.path = value;
    config.startSeconds = String(startSeconds.value);
    config.durationSeconds = String(durationSeconds.value);
    const outcome = await props.store.execute('tts.audio-preview', config);
    const result = outcome.result as Record<string, unknown> | undefined;
    if (result && typeof result.wavBase64 === 'string') {
      // The plugin CSP allows blob: media but not data: URLs, so decode the
      // base64 into a Blob and hand the player an object URL.
      const binary = atob(result.wavBase64);
      const bytes = new Uint8Array(binary.length);
      for (let index = 0; index < binary.length; index++) bytes[index] = binary.charCodeAt(index);
      previewAudio?.pause();
      if (previewUrl.value) URL.revokeObjectURL(previewUrl.value);
      previewUrl.value = URL.createObjectURL(new Blob([bytes.buffer], { type: 'audio/wav' }));
      previewAudio = new Audio(previewUrl.value);
      void previewAudio.play();
    }
  } catch (failure) {
    feedback.value = { ok: false, message: failureMessage(failure) };
  } finally {
    previewing.value = false;
  }
}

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
  normalizeTrim();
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
    peaks.value = [];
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
  <div class="references-layout">
    <section class="panel" data-tour="references" :aria-label="t(locale, 'referencesTitle')">
      <header class="panel__head">
        <h2>{{ t(locale, 'referencesTitle') }}</h2>
        <span class="chip">{{ t(locale, 'referencesCount', { count: references.length }) }}</span>
      </header>
      <p v-if="references.length === 0" class="panel__hint">{{ t(locale, 'referencesEmpty') }}</p>

      <div v-if="references.length" class="reference-list">
        <div v-for="item in references" :key="item.id" class="reference">
          <div class="reference__meta">
            <strong>{{ item.name }}</strong>
            <span class="muted">· {{ item.language || '—' }} · {{ item.duration.toFixed(1) }}s</span>
            <p class="reference__transcript">{{ item.transcript }}</p>
          </div>
          <div class="reference__actions">
            <button class="btn-ghost" :disabled="testingId === item.id" @click="test(item)">{{ t(locale, 'referencesTest') }}</button>
            <button class="btn-ghost danger" :disabled="deletingId === item.id" @click="remove(item)">{{ t(locale, 'referencesDelete') }}</button>
          </div>
        </div>
      </div>

      <label class="field-label" for="ref-name">{{ t(locale, 'referencesName') }}</label>
      <input id="ref-name" v-model="name" class="input" :placeholder="t(locale, 'referencesNamePlaceholder')" />

      <span class="field-label">{{ t(locale, 'referencesFile') }}</span>
      <div
        class="dropzone"
        :class="{ 'dropzone--active': dragging }"
        role="button"
        tabindex="0"
        data-tour="ref-pick"
        @click="pickFile"
        @keydown="onDropzoneKeydown"
        @dragenter.prevent="dragDepth += 1"
        @dragover.prevent
        @dragleave.prevent="dragDepth = Math.max(0, dragDepth - 1)"
        @drop.prevent="onDrop"
      >
        <template v-if="sourceName">
          <strong>{{ sourceName }}</strong>
          <span class="muted">{{ t(locale, 'referencesDropReplace') }}</span>
        </template>
        <template v-else>
          <strong>{{ t(locale, 'referencesDropTitle') }}</strong>
          <span class="muted">{{ t(locale, 'referencesDropHint') }}</span>
        </template>
      </div>
      <input v-model="source" class="input" :placeholder="t(locale, 'referencesPathPlaceholder')" />

      <div class="field-row">
        <div class="field-row__grow">
          <label class="field-label" for="ref-transcript">{{ t(locale, 'referencesTranscript') }}</label>
          <input id="ref-transcript" v-model="transcript" class="input" :placeholder="t(locale, 'referencesTranscriptPlaceholder')" />
        </div>
        <div>
          <label class="field-label" for="ref-language">{{ t(locale, 'referencesLanguage') }}</label>
          <LanguageSelect v-model="language" input-id="ref-language" :ids="REFERENCE_LANGUAGES" :locale="locale" :auto-label="t(locale, 'referencesLanguagePlaceholder')" class="input" />
        </div>
        <div>
          <span class="field-label">&nbsp;</span>
          <button class="btn-ghost" :disabled="transcribing || !source.trim()" :title="t(locale, 'referencesAutoHint')" @click="transcribe">
            {{ transcribing ? t(locale, 'referencesAutoRunning') : t(locale, 'referencesAuto') }}
          </button>
        </div>
      </div>
    </section>

    <section class="panel panel--accent" :aria-label="t(locale, 'referencesTrim')">
      <header class="panel__head">
        <h2><span class="dot dot--cyan" /> {{ t(locale, 'referencesTrim') }}</h2>
        <span class="panel__tag">SAMPLER // WAVE</span>
      </header>

      <div class="sampler-readout">
        <span class="cyan">IN {{ startSeconds.toFixed(1) }}s</span>
        <span class="orange">DUR {{ durationSeconds.toFixed(1) }}s</span>
        <span class="muted">OUT {{ endSeconds.toFixed(1) }}s</span>
      </div>

      <WaveformTrim
        v-model:start="startSeconds"
        v-model:duration="durationSeconds"
        :max="sliderMax"
        :peaks="peaks"
        @update:start="normalizeTrim"
        @update:duration="normalizeTrim"
      />
      <p v-if="probing" class="panel__hint">{{ t(locale, 'referencesProbing') }}</p>

      <div class="sampler-controls">
        <button class="btn-ghost" :disabled="previewing || !source.trim()" @click="preview">
          ▶ {{ previewing ? t(locale, 'referencesPreviewing') : t(locale, 'referencesPreview') }}
        </button>
        <div class="preset-chips">
          <button
            v-for="seconds in [5, 10, 15, 30]"
            :key="seconds"
            class="chip chip--button"
            :class="{ 'chip--active': Math.abs(durationSeconds - seconds) < 0.05 }"
            @click="applyPreset(seconds)"
          >{{ seconds }}s</button>
        </div>
      </div>

      <div class="field-row">
        <div>
          <label class="field-label" for="ref-start">{{ t(locale, 'referencesTrimStart') }}</label>
          <input id="ref-start" v-model.number="startSeconds" class="input input--narrow" type="number" min="0" :max="sliderMax" step="0.1" @change="normalizeTrim" />
        </div>
        <div>
          <label class="field-label" for="ref-duration">{{ t(locale, 'referencesTrimDuration') }}</label>
          <input id="ref-duration" v-model.number="durationSeconds" class="input input--narrow" type="number" min="2" max="30" step="0.1" @change="normalizeTrim" />
        </div>
        <div class="field-row__end">
          <button class="btn-ghost btn-ghost--small" title="debug">JSON</button>
        </div>
      </div>

      <pre v-if="debugOpen && debugJson" class="debug-json">{{ debugJson }}</pre>

      <button class="btn-primary btn-primary--block" data-tour="ref-upload" :disabled="!canUpload" @click="upload">
        {{ uploading ? t(locale, 'referencesUploading') : t(locale, 'referencesUpload') }}
      </button>
      <p v-if="feedback" :class="feedback.ok ? 'ok-text' : 'error-text'" role="status">{{ feedback.message }}</p>
    </section>
  </div>
</template>
