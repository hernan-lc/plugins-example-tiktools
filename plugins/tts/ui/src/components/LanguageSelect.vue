<script setup lang="ts">
import { computed } from 'vue';
import type { Locale } from '../i18n/index.ts';

/** Accessible native select with human language labels. The option value stays
 * the stable language id used by the backend; the label is only presentation. */
const props = defineProps<{
  modelValue: string;
  ids: string[];
  locale: Locale;
  inputId: string;
  autoLabel?: string;
  disabled?: boolean;
}>();
const emit = defineEmits<{
  'update:modelValue': [value: string];
}>();

const value = computed({
  get: () => props.modelValue,
  set: (next: string) => emit('update:modelValue', next),
});

function capitalize(text: string): string {
  return text.length === 0 ? text : text.charAt(0).toLocaleUpperCase(props.locale) + text.slice(1);
}

function languageName(id: string): string {
  try {
    const names = new Intl.DisplayNames([props.locale], { type: 'language' });
    return capitalize(names.of(id) ?? id);
  } catch {
    return id;
  }
}

const options = computed(() =>
  props.ids.map((id) => ({ id, label: `${languageName(id)} · ${id}` })),
);
</script>

<template>
  <select :id="inputId" v-model="value" :disabled="disabled">
    <option v-if="autoLabel !== undefined" value="">{{ autoLabel }}</option>
    <option v-for="item in options" :key="item.id" :value="item.id">{{ item.label }}</option>
  </select>
</template>
