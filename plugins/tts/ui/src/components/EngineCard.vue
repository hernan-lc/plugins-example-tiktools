<script setup lang="ts">
import { computed } from 'vue';
import { t, type Locale } from '../i18n/index.ts';
import type { AsrStatus, EngineStatus } from '../types.ts';
import type { LiveProgress, useTts } from '../use-tts.ts';

const props = defineProps<{
  locale: Locale;
  engine: EngineStatus | null;
  asr: AsrStatus | null;
  liveProgress: LiveProgress | null;
  busy: boolean;
  store: ReturnType<typeof useTts>;
}>();

const provider = computed({
  get: () => props.store.provider.value,
  set: (value: 'supertonic' | 'reverb-tts') => {
    props.store.provider.value = value;
    void props.store.refresh();
  },
});

function statusKey(status?: string): string {
  switch (status) {
    case 'ready': return 'engineReady';
    case 'downloading': return 'engineDownloading';
    case 'loading': return 'engineLoading';
    case 'failed': return 'engineFailed';
    default: return 'engineIdle';
  }
}

function badgeClass(status?: string): string {
  if (status === 'ready') return 'badge badge--ready';
  if (status === 'failed') return 'badge badge--failed';
  if (status === 'downloading' || status === 'loading') return 'badge badge--busy';
  return 'badge';
}

const engineStatus = computed(() => props.engine?.preparation.status ?? 'idle');
const asrStatus = computed(() => props.asr?.preparation.status ?? 'idle');
const enginePercent = computed(() => {
  const progress = props.engine?.preparation.progress;
  return typeof progress === 'number' ? Math.round(progress * 100) : undefined;
});
const asrPercent = computed(() => {
  const progress = props.asr?.preparation.progress;
  return typeof progress === 'number' ? Math.round(progress * 100) : undefined;
});
const working = computed(() => engineStatus.value === 'downloading' || engineStatus.value === 'loading');
const asrWorking = computed(() => asrStatus.value === 'downloading' || asrStatus.value === 'loading');
</script>

<template>
  <section class="card" data-tour="engine" :aria-label="t(locale, 'engineTitle')">
    <div class="card__head">
      <h2>{{ t(locale, 'engineTitle') }}</h2>
      <span :class="badgeClass(engineStatus)" role="status">
        {{ t(locale, statusKey(engineStatus)) }}<template v-if="enginePercent !== undefined && working"> {{ enginePercent }}%</template>
      </span>
    </div>

    <div class="row">
      <div class="field">
        <label for="engine-provider">{{ t(locale, 'engineProvider') }}</label>
        <select id="engine-provider" v-model="provider" :disabled="working">
          <option value="supertonic">supertonic</option>
          <option value="reverb-tts">reverb-tts</option>
        </select>
      </div>
      <button
        class="primary"
        data-tour="engine-prepare"
        :disabled="working || engine?.ready"
        @click="store.prepareEngine"
      >
        {{ working ? t(locale, 'enginePreparing') : t(locale, 'enginePrepare') }}
      </button>
    </div>
    <p class="card__hint">
      {{ provider === 'reverb-tts' ? t(locale, 'engineReverbHint') : t(locale, 'engineSupertonicHint') }}
    </p>

    <div
      v-if="working"
      class="progress"
      :class="{ 'progress--indeterminate': enginePercent === undefined }"
      role="progressbar"
      :aria-valuenow="enginePercent"
      aria-valuemin="0"
      aria-valuemax="100"
    >
      <div class="progress__bar" :style="enginePercent === undefined ? undefined : { width: `${enginePercent}%` }" />
    </div>
    <p v-if="engine?.preparation.error" class="error-text">{{ engine.preparation.error }}</p>
    <p v-else-if="liveProgress && engineStatus !== 'ready'" class="card__hint">{{ liveProgress.message }}</p>

    <div class="card__head" data-tour="asr">
      <h2>{{ t(locale, 'asrTitle') }}</h2>
      <span :class="badgeClass(asrStatus)" role="status">
        {{ t(locale, statusKey(asrStatus)) }}<template v-if="asrPercent !== undefined && asrWorking"> {{ asrPercent }}%</template>
      </span>
    </div>
    <div class="row row--center row--end">
      <button :disabled="asrWorking || asr?.ready" @click="store.prepareAsr">
        {{ asrWorking ? t(locale, 'enginePreparing') : t(locale, 'enginePrepare') }}
      </button>
    </div>
    <div
      v-if="asrWorking"
      class="progress"
      :class="{ 'progress--indeterminate': asrPercent === undefined }"
      role="progressbar"
      :aria-valuenow="asrPercent"
      aria-valuemin="0"
      aria-valuemax="100"
    >
      <div class="progress__bar" :style="asrPercent === undefined ? undefined : { width: `${asrPercent}%` }" />
    </div>
    <p v-if="asr?.preparation.error" class="error-text">{{ asr.preparation.error }}</p>
  </section>
</template>
