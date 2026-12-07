import type { DefineComponent } from 'vue';

declare const component: DefineComponent<{
  start: number;
  duration: number;
  max?: number;
}>;

export default component;
