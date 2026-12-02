<script setup lang="ts">
import { computed } from 'vue';

/** Dual-thumb range slider for audio trimming: start (min) and end (max)
 * bounds over a fixed 0-30s window (references are capped at 30 seconds).
 * Two overlapping native range inputs keep keyboard and assistive semantics. */
const props = defineProps<{
  start: number;
  duration: number;
  max?: number;
}>();
const emit = defineEmits<{
  'update:start': [value: number];
  'update:duration': [value: number];
}>();

const limit = computed(() => props.max ?? 30);
const end = computed(() => Math.min(limit.value, props.start + props.duration));

function onStart(event: Event): void {
  const value = Number((event.target as HTMLInputElement).value);
  const clamped = Math.min(value, end.value - 1);
  emit('update:start', Math.max(0, clamped));
}
function onEnd(event: Event): void {
  const value = Number((event.target as HTMLInputElement).value);
  const clamped = Math.max(value, props.start + 1);
  emit('update:duration', Math.min(limit.value, clamped) - props.start);
}
</script>

<template>
  <div class="trim">
    <div class="trim__track">
      <div
        class="trim__selection"
        :style="{ left: `${(start / limit) * 100}%`, width: `${((end - start) / limit) * 100}%` }"
      />
      <input
        class="trim__range"
        type="range"
        min="0"
        :max="limit"
        step="0.5"
        :value="start"
        aria-label="trim start"
        @input="onStart"
      />
      <input
        class="trim__range"
        type="range"
        min="0"
        :max="limit"
        step="0.5"
        :value="end"
        aria-label="trim end"
        @input="onEnd"
      />
    </div>
    <div class="trim__labels">
      <span>{{ start.toFixed(1) }}s</span>
      <span>{{ duration.toFixed(1) }}s</span>
      <span>{{ end.toFixed(1) }}s</span>
    </div>
  </div>
</template>
