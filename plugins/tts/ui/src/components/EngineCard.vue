<script setup lang="ts">
import { computed, ref } from 'vue';
import { t, type Locale } from '../i18n/index.ts';
import type { EngineStatus } from '../types.ts';
import type { useTts } from '../use-tts.ts';

const props = defineProps<{
  locale: Locale;
  store: ReturnType<typeof useTts>;
}>();

const deleting = ref('');

const supertonic = computed(() => props.store.engines.value.supertonic);
const reverb = computed(() => props.store.engines.value['reverb-tts']);
const asr = computed(() => props.store.asr.value);
const live = computed(() => props.store.liveProgress.value);

function stateOf(status: EngineStatus | null): 'ready' | 'downloading' | 'loading' | 'failed' | 'idle' {
  if (status?.ready) return 'ready';
  return status?.preparation.status ?? 'idle';
}

function stateLabel(state: string): string {
  const keys: Record<string, string> = {
    ready: 'engineReady',
    downloading: 'engineDownloading',
    loading: 'engineLoading',
    failed: 'engineFailed',
    idle: 'engineIdle',
  };
  return t(props.locale, (keys[state] ?? 'engineIdle') as never);
}

function progressOf(status: EngineStatus | null): number | null {
  const state = status?.preparation.status;
  if (state !== 'downloading' && state !== 'loading') return null;
  if (state === 'loading') return null;
  const progress = status?.preparation.progress ?? live.value?.progress;
  return typeof progress === 'number' ? progress : null;
}

const asrProgress = computed(() => {
  const state = asr.value?.preparation.status;
  if (state !== 'downloading') return null;
  return typeof asr.value?.preparation.progress === 'number' ? asr.value.preparation.progress : null;
});

async function removeModels(target: 'supertonic' | 'reverb-tts' | 'asr', label: string): Promise<void> {
  if (deleting.value) return;
  if (!window.confirm(t(props.locale, 'engineDeleteConfirm', { name: label }))) return;
  deleting.value = target;
  try {
    await props.store.deleteModels(target);
  } catch {
    // The next poll surfaces the real state; deletion failures are transient.
  } finally {
    deleting.value = '';
  }
}
</script>

<template>
  <div class="engine-layout">
    <h2 class="engine-title">
      {{ t(locale, 'modelsTitle') }}
      <span class="panel__tag">RUNTIMES LOCALES · {{ t(locale, 'engineVisualSelect') }}</span>
    </h2>

    <label class="autoprepare" data-tour="engine-autoprepare">
      <input type="checkbox" :checked="store.autoPrepare.value" @change="store.setAutoPrepare(($event.target as HTMLInputElement).checked)" />
      <span class="autoprepare__track"><span class="autoprepare__thumb" /></span>
      <span>
        <strong>{{ t(locale, 'engineAutoPrepare') }}</strong>
        <small class="muted">{{ t(locale, 'engineAutoPrepareHint') }}</small>
      </span>
    </label>

    <div class="engine-panels">
      <section class="panel" data-tour="engine">
        <header class="panel__head">
          <h3>{{ t(locale, 'engineModelTitle') }}</h3>
          <span class="chip" :class="`chip--${stateOf(store.engine.value)}`">{{ stateLabel(stateOf(store.engine.value)) }}</span>
          <span class="chip" :class="store.engine.value?.cached ? 'chip--cached' : 'chip--missing'">
            {{ store.engine.value?.cached ? t(locale, 'engineCached') : t(locale, 'engineNotCached') }}
          </span>
        </header>
        <p class="panel__hint">{{ t(locale, 'engineSelectHint') }}</p>

        <div class="provider-rack">
          <button
            class="provider"
            :class="{ 'provider--active': store.provider.value === 'supertonic' }"
            @click="store.setProvider('supertonic')"
          >
            <span class="provider__head">
              <span class="dot" :class="store.provider.value === 'supertonic' ? 'dot--cyan' : 'dot--off'" />
              <strong>supertonic</strong>
              <span class="chip chip--mini">{{ store.provider.value === 'supertonic' ? t(locale, 'engineActiveBadge') : 'ONNX' }}</span>
            </span>
            <span class="provider__desc">{{ t(locale, 'engineSupertonicHint') }}</span>
            <span class="provider__foot">
              <span class="muted">ONNX · ~180 MB</span>
              <span v-if="supertonic?.cached" class="cached-mark">✓ {{ t(locale, 'engineCacheShort') }}</span>
            </span>
            <span
              v-if="supertonic?.cached"
              class="provider__delete"
              :title="t(locale, 'engineDeleteModels')"
              @click.stop="removeModels('supertonic', 'supertonic')"
            >✕</span>
          </button>

          <button
            class="provider"
            :class="{ 'provider--active': store.provider.value === 'reverb-tts' }"
            @click="store.setProvider('reverb-tts')"
          >
            <span class="provider__head">
              <span class="dot" :class="store.provider.value === 'reverb-tts' ? 'dot--cyan' : 'dot--off'" />
              <strong>reverb-tts</strong>
              <span class="chip chip--mini">{{ t(locale, 'engineCloneBadge') }}</span>
            </span>
            <span class="provider__desc">{{ t(locale, 'engineReverbHint') }}</span>
            <span class="provider__foot">
              <span class="muted">CLONE · ~1.4 GB</span>
              <span v-if="reverb?.cached" class="cached-mark">✓ {{ t(locale, 'engineCacheShort') }}</span>
            </span>
            <span
              v-if="reverb?.cached"
              class="provider__delete"
              :title="t(locale, 'engineDeleteModels')"
              @click.stop="removeModels('reverb-tts', 'reverb-tts')"
            >✕</span>
          </button>
        </div>

        <div v-if="progressOf(store.engine.value) !== null" class="progress">
          <div class="progress__bar" :style="{ width: `${Math.round((progressOf(store.engine.value) ?? 0) * 100)}%` }" />
        </div>
        <div v-else-if="store.engine.value?.preparation.status === 'loading'" class="progress progress--indeterminate"><div class="progress__bar" /></div>
        <p v-if="store.engine.value?.preparation.error" class="error-text">{{ store.engine.value.preparation.error }}</p>

        <button
          class="btn-primary btn-primary--block"
          data-tour="engine-prepare"
          :disabled="store.busy.value"
          @click="store.prepareEngine()"
        >
          ⚡ {{ t(locale, 'enginePrepareProvider', { provider: store.provider.value }) }}
        </button>
      </section>

      <section class="panel">
        <header class="panel__head">
          <h3>{{ t(locale, 'asrTitle') }}</h3>
          <span class="chip" :class="`chip--${asr?.preparation.status ?? 'idle'}`">{{ stateLabel(asr?.preparation.status ?? 'idle') }}</span>
          <span class="chip" :class="asr?.cached ? 'chip--cached' : 'chip--missing'">
            {{ asr?.cached ? t(locale, 'engineCached') : t(locale, 'engineNotCached') }}
          </span>
        </header>
        <p class="panel__hint">{{ t(locale, 'asrHint') }}</p>

        <div class="asr-box">
          <div>
            <strong class="cyan">ASR // WHISPER LOCAL</strong>
            <p class="muted">{{ t(locale, 'asrBoxHint') }}</p>
          </div>
          <button class="btn-ghost" :disabled="store.busy.value" @click="store.prepareAsr()">{{ t(locale, 'enginePrepare') }}</button>
        </div>
        <div v-if="asrProgress !== null" class="progress">
          <div class="progress__bar" :style="{ width: `${Math.round(asrProgress * 100)}%` }" />
        </div>
        <div v-else-if="asr?.preparation.status === 'loading'" class="progress progress--indeterminate"><div class="progress__bar" /></div>
        <p v-if="asr?.preparation.error" class="error-text">{{ asr.preparation.error }}</p>

        <button v-if="asr?.cached" class="btn-ghost danger" :disabled="deleting === 'asr'" @click="removeModels('asr', 'ASR')">
          {{ t(locale, 'engineDeleteModels') }}
        </button>
      </section>
    </div>
  </div>
</template>
