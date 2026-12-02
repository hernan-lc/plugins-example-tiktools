<script setup lang="ts">
import { computed, ref } from 'vue';
import { t, type Locale } from '../i18n/index.ts';
import type { VoiceReference } from '../types.ts';
import type { useTts } from '../use-tts.ts';

const props = defineProps<{
  locale: Locale;
  references: VoiceReference[];
  store: ReturnType<typeof useTts>;
}>();

const name = ref('');
const source = ref('');
const transcript = ref('');
const language = ref('');
const startSeconds = ref('0');
const durationSeconds = ref('');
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
    const start = Number.parseFloat(startSeconds.value);
    if (Number.isFinite(start) && start > 0) config.startSeconds = String(start);
    const duration = Number.parseFloat(durationSeconds.value);
    if (Number.isFinite(duration) && duration > 0) config.durationSeconds = String(duration);
    const outcome = await props.store.uploadReference(config);
    feedback.value = { ok: true, message: outcome.summary };
    name.value = '';
    source.value = '';
    transcript.value = '';
    durationSeconds.value = '';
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
        <input id="ref-language" v-model="language" type="text" :placeholder="t(locale, 'referencesLanguagePlaceholder')" maxlength="8" />
      </div>
      <div class="field field--narrow">
        <label for="ref-start">{{ t(locale, 'referencesTrimStart') }}</label>
        <input id="ref-start" v-model="startSeconds" type="text" inputmode="decimal" />
      </div>
      <div class="field field--narrow">
        <label for="ref-duration">{{ t(locale, 'referencesTrimDuration') }}</label>
        <input id="ref-duration" v-model="durationSeconds" type="text" inputmode="decimal" placeholder="2-30" />
      </div>
      <button class="primary" data-tour="ref-upload" :disabled="!canUpload" @click="upload">
        {{ uploading ? t(locale, 'referencesUploading') : t(locale, 'referencesUpload') }}
      </button>
    </div>

    <p v-if="feedback" :class="feedback.ok ? 'ok-text' : 'error-text'" role="status">{{ feedback.message }}</p>
  </section>
</template>
