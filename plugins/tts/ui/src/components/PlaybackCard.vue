<script setup lang="ts">
import { ref } from 'vue';
import { t, type Locale } from '../i18n/index.ts';
import { icon } from '@tiktools/plugin-ui/icons';
import type { useTts } from '../use-tts.ts';

const pauseIcon = icon('pause');
const playIcon = icon('play');
const stopIcon = icon('stop');
const props = defineProps<{
  locale: Locale;
  store: ReturnType<typeof useTts>;
}>();

const feedback = ref('');
const pending = ref(false);

async function control(action: 'audio-pause' | 'audio-resume' | 'audio-stop') {
  if (pending.value) return;
  pending.value = true;
  feedback.value = '';
  try {
    const outcome = await props.store.playback(action);
    feedback.value = t(props.locale, 'playbackResult', { summary: outcome.summary });
  } catch (failure) {
    feedback.value = failure instanceof Error ? failure.message : String(failure);
  } finally {
    pending.value = false;
  }
}
</script>

<template>
  <section class="card" data-tour="playback" :aria-label="t(locale, 'playbackTitle')">
    <div class="card__head">
      <h2>{{ t(locale, 'playbackTitle') }}</h2>
    </div>
    <div class="row">
      <button :disabled="pending" @click="control('audio-pause')"><span class="btn-icon" v-html="pauseIcon" />{{ t(locale, 'playbackPause') }}</button>
      <button :disabled="pending" @click="control('audio-resume')"><span class="btn-icon" v-html="playIcon" />{{ t(locale, 'playbackResume') }}</button>
      <button class="danger" :disabled="pending" @click="control('audio-stop')"><span class="btn-icon" v-html="stopIcon" />{{ t(locale, 'playbackStop') }}</button>
    </div>
    <p v-if="feedback" class="card__hint" role="status">{{ feedback }}</p>
  </section>
</template>
