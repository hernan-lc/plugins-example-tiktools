<script setup lang="ts">
import { ref } from 'vue';
import { t, type Locale } from '../i18n/index.ts';
import { asRecord, readStrings } from '../types.ts';
import type { useTts } from '../use-tts.ts';

const props = defineProps<{
  locale: Locale;
  store: ReturnType<typeof useTts>;
}>();

interface ProviderRow {
  provider: string;
  cached: boolean;
  active: boolean;
  ready: boolean;
}

const running = ref(false);
const report = ref<Record<string, unknown> | null>(null);
const error = ref('');
const providers = ref<ProviderRow[]>([]);
const nextSteps = ref<string[]>([]);

async function run() {
  if (running.value) return;
  running.value = true;
  error.value = '';
  try {
    const result = await props.store.doctor();
    report.value = result;
    nextSteps.value = readStrings(result.nextSteps);
    const rows: ProviderRow[] = [];
    if (Array.isArray(result.providers)) {
      for (const item of result.providers) {
        const row = asRecord(item);
        if (!row) continue;
        rows.push({
          provider: typeof row.provider === 'string' ? row.provider : '?',
          cached: row.cached === true,
          active: row.active === true,
          ready: row.ready === true,
        });
      }
    }
    providers.value = rows;
  } catch (failure) {
    error.value = failure instanceof Error ? failure.message : String(failure);
  } finally {
    running.value = false;
  }
}
</script>

<template>
  <details class="card doctor">
    <summary>{{ t(locale, 'doctorTitle') }}</summary>
    <div class="row" style="margin-top: 10px">
      <button :disabled="running" @click="run">
        {{ running ? t(locale, 'doctorRunning') : t(locale, 'doctorRun') }}
      </button>
    </div>
    <p v-if="error" class="error-text">{{ error }}</p>
    <template v-if="report">
      <table v-if="providers.length">
        <thead>
          <tr>
            <th>{{ t(locale, 'doctorProviders') }}</th>
            <th>{{ t(locale, 'doctorCached') }}</th>
            <th>{{ t(locale, 'doctorActive') }}</th>
            <th>{{ t(locale, 'doctorReady') }}</th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="row in providers" :key="row.provider">
            <td>{{ row.provider }}</td>
            <td>{{ row.cached ? '✓' : '—' }}</td>
            <td>{{ row.active ? '✓' : '—' }}</td>
            <td>{{ row.ready ? '✓' : '—' }}</td>
          </tr>
        </tbody>
      </table>
      <div v-if="nextSteps.length">
        <h3 style="margin: 0; font-size: 13px">{{ t(locale, 'doctorNextSteps') }}</h3>
        <ol class="doctor__steps">
          <li v-for="step in nextSteps" :key="step">{{ step }}</li>
        </ol>
      </div>
    </template>
  </details>
</template>
