<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue';

/**
 * Waveform trim sampler: draws real decoded peaks and lets the user drag the
 * IN/OUT edges (or the whole region) over the wave. Numeric inputs outside
 * this component remain the exact-entry path; the canvas is the spatial one.
 */
const props = defineProps<{
  start: number;
  duration: number;
  max: number;
  peaks: number[];
}>();
const emit = defineEmits<{
  'update:start': [value: number];
  'update:duration': [value: number];
}>();

const MIN_SELECTION = 0.5;
const HANDLE_PX = 10;

const canvas = ref<HTMLCanvasElement | null>(null);
const wrap = ref<HTMLDivElement | null>(null);
let dragging: 'start' | 'end' | 'region' | null = null;
let grabOffset = 0;
let width = 0;
let height = 0;
let resizeObserver: ResizeObserver | undefined;

const end = computed(() => Math.min(props.max, props.start + props.duration));

function clamp(value: number, min: number, max: number): number {
  return Math.min(max, Math.max(min, value));
}

function round(value: number): number {
  return Number(value.toFixed(1));
}

function xOf(seconds: number): number {
  return props.max > 0 ? (seconds / props.max) * width : 0;
}

function secondsAt(clientX: number): number {
  const rect = canvas.value?.getBoundingClientRect();
  if (!rect || rect.width === 0) return 0;
  return clamp(((clientX - rect.left) / rect.width) * props.max, 0, props.max);
}

function apply(nextStart: number, nextDuration: number): void {
  const start = round(clamp(nextStart, 0, props.max));
  const maxDuration = Math.max(MIN_SELECTION, props.max - start);
  const duration = round(clamp(nextDuration, Math.min(MIN_SELECTION, maxDuration), maxDuration));
  emit('update:start', start);
  emit('update:duration', duration);
}

function draw(): void {
  const element = canvas.value;
  if (!element || width === 0 || height === 0) return;
  const ratio = window.devicePixelRatio || 1;
  element.width = Math.round(width * ratio);
  element.height = Math.round(height * ratio);
  const ctx = element.getContext('2d');
  if (!ctx) return;
  ctx.scale(ratio, ratio);
  ctx.clearRect(0, 0, width, height);

  const waveHeight = height - 18;
  const mid = waveHeight / 2;
  const startX = xOf(props.start);
  const endX = xOf(end.value);

  // Dimmed backing so the selection reads as a lit region on a dark wave.
  ctx.fillStyle = 'rgba(8, 10, 14, 0.9)';
  ctx.fillRect(0, 0, width, waveHeight);

  const bars = props.peaks.length > 0 ? props.peaks : new Array(120).fill(0.04);
  const barWidth = width / bars.length;
  for (let index = 0; index < bars.length; index++) {
    const x = index * barWidth;
    const amplitude = Math.max(0.03, bars[index] ?? 0);
    const barHeight = amplitude * (waveHeight - 6);
    const inSelection = x + barWidth / 2 >= startX && x + barWidth / 2 <= endX;
    ctx.fillStyle = inSelection ? '#ff8c42' : 'rgba(34, 211, 238, 0.75)';
    ctx.fillRect(x + barWidth * 0.15, mid - barHeight / 2, Math.max(1, barWidth * 0.7), barHeight);
  }

  // Dim outside the selection so the eye goes to what will be cloned.
  ctx.fillStyle = 'rgba(5, 7, 10, 0.55)';
  ctx.fillRect(0, 0, startX, waveHeight);
  ctx.fillRect(endX, 0, width - endX, waveHeight);

  // Edge lines and grab handles.
  ctx.fillStyle = '#ff5c1a';
  ctx.fillRect(startX - 1, 0, 2, waveHeight);
  ctx.fillRect(endX - 1, 0, 2, waveHeight);
  ctx.fillStyle = '#ffd7bd';
  for (const edge of [startX, endX]) {
    ctx.fillRect(edge - 3, mid - 9, 6, 18);
  }

  // Ruler.
  ctx.fillStyle = 'rgba(122, 132, 148, 0.9)';
  ctx.font = '9px ui-monospace, monospace';
  ctx.textAlign = 'center';
  const ticks = 4;
  for (let index = 0; index <= ticks; index++) {
    const seconds = (props.max / ticks) * index;
    const x = xOf(seconds);
    ctx.fillRect(x, waveHeight + 2, 1, 4);
    ctx.fillText(`${round(seconds)}s`, clamp(x, 14, width - 14), height - 4);
  }
}

function measure(): void {
  const element = wrap.value;
  if (!element) return;
  const rect = element.getBoundingClientRect();
  width = rect.width;
  height = rect.height;
  draw();
}

function hit(clientX: number): 'start' | 'end' | 'region' | null {
  const rect = canvas.value?.getBoundingClientRect();
  if (!rect) return null;
  const x = clientX - rect.left;
  const startX = xOf(props.start);
  const endX = xOf(end.value);
  if (Math.abs(x - startX) <= HANDLE_PX) return 'start';
  if (Math.abs(x - endX) <= HANDLE_PX) return 'end';
  if (x > startX && x < endX) return 'region';
  return null;
}

function onPointerDown(event: PointerEvent): void {
  if (props.max <= 0) return;
  const zone = hit(event.clientX);
  if (zone) {
    dragging = zone;
    grabOffset = secondsAt(event.clientX) - props.start;
  } else {
    // Click outside the region moves the nearest edge, like a sampler.
    const seconds = secondsAt(event.clientX);
    dragging = Math.abs(seconds - props.start) <= Math.abs(seconds - end.value) ? 'start' : 'end';
    move(event);
  }
  canvas.value?.setPointerCapture(event.pointerId);
}

function move(event: PointerEvent): void {
  if (!dragging) return;
  const seconds = secondsAt(event.clientX);
  if (dragging === 'start') {
    const nextStart = Math.min(seconds, end.value - MIN_SELECTION);
    apply(nextStart, end.value - clamp(nextStart, 0, end.value - MIN_SELECTION));
  } else if (dragging === 'end') {
    apply(props.start, Math.max(seconds, props.start + MIN_SELECTION) - props.start);
  } else {
    const length = props.duration;
    apply(clamp(seconds - grabOffset, 0, Math.max(0, props.max - length)), length);
  }
}

function onPointerMove(event: PointerEvent): void {
  move(event);
}

function onPointerUp(): void {
  dragging = null;
}

watch(() => [props.start, props.duration, props.max, props.peaks], draw, { deep: true });

onMounted(() => {
  measure();
  resizeObserver = new ResizeObserver(measure);
  if (wrap.value) resizeObserver.observe(wrap.value);
});

onBeforeUnmount(() => {
  resizeObserver?.disconnect();
});
</script>

<template>
  <div ref="wrap" class="waveform-trim">
    <canvas
      ref="canvas"
      class="waveform-trim__canvas"
      role="slider"
      :aria-valuemin="0"
      :aria-valuemax="max"
      :aria-valuenow="start"
      @pointerdown="onPointerDown"
      @pointermove="onPointerMove"
      @pointerup="onPointerUp"
    />
  </div>
</template>
