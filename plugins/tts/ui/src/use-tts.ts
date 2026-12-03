import { computed, onBeforeUnmount, ref, type Ref } from 'vue';
import { PluginBroker } from '@tiktools/plugin-ui';
import {
  readAsrStatus,
  readEngineStatus,
  readReferences,
  type ActionOutcome,
  type AsrStatus,
  type EngineStatus,
  type VoiceReference,
} from './types.ts';

export const PLUGIN_ID = 'tts';
const POLL_MS = 2500;

export interface LiveProgress {
  state: 'downloading' | 'loading' | 'ready' | 'failed';
  progress?: number;
  message: string;
}

/**
 * Shared Local TTS page state: one broker client, engine/ASR status polling,
 * live progress events, the voice reference store, playback controls and the
 * doctor report. Every broker round trip is guarded by an epoch so a slow
 * response can never overwrite fresher state.
 */
export function useTts() {
  const broker = new PluginBroker();
  const transport = broker.transport();
  const provider: Ref<'supertonic' | 'reverb-tts'> = ref('supertonic');
  const engines = ref<Record<'supertonic' | 'reverb-tts', EngineStatus | null>>({
    supertonic: null,
    'reverb-tts': null,
  });
  const engine = computed(() => engines.value[provider.value]);
  const asr = ref<AsrStatus | null>(null);
  const references = ref<VoiceReference[]>([]);
  const liveProgress = ref<LiveProgress | null>(null);
  const bootError = ref('');
  const preparing = ref(false);
  const asrPreparing = ref(false);
  const loaded = ref(false);
  let epoch = 0;
  let disposed = false;
  let timer: ReturnType<typeof setInterval> | undefined;
  let unsubscribeProgress: (() => void) | undefined;

  const busy = computed(
    () =>
      engine.value?.preparation.status === 'downloading'
      || engine.value?.preparation.status === 'loading'
      || asr.value?.preparation.status === 'downloading'
      || asr.value?.preparation.status === 'loading',
  );

  async function execute(action: string, config: Record<string, unknown>): Promise<ActionOutcome> {
    const outcome = (await broker.executeAction(action, config)) as ActionOutcome;
    if (!outcome.ok) throw new Error(outcome.error || outcome.summary || `${action} failed`);
    return outcome;
  }

  async function refresh() {
    if (disposed || document.hidden) return;
    const generation = epoch;
    try {
      const [supertonicOutcome, reverbOutcome, asrOutcome, referencesOutcome] = await Promise.all([
        broker.executeAction('tts.status', { provider: 'supertonic' }) as Promise<ActionOutcome>,
        broker.executeAction('tts.status', { provider: 'reverb-tts' }) as Promise<ActionOutcome>,
        broker.executeAction('tts.asr-status', {}) as Promise<ActionOutcome>,
        broker.executeAction('tts.reference-list', {}) as Promise<ActionOutcome>,
      ]);
      if (disposed || generation !== epoch) return;
      engines.value = {
        supertonic: readEngineStatus(supertonicOutcome.result),
        'reverb-tts': readEngineStatus(reverbOutcome.result),
      };
      asr.value = readAsrStatus(asrOutcome.result);
      references.value = readReferences(referencesOutcome.result);
      bootError.value = '';
      loaded.value = true;
    } catch (failure) {
      if (!disposed && generation === epoch) {
        bootError.value = failure instanceof Error ? failure.message : String(failure);
      }
    }
  }

  async function prepareEngine() {
    if (preparing.value) return;
    preparing.value = true;
    try {
      await execute('tts.prepare', { provider: provider.value });
    } catch {
      // Preparation continues in the background; the next poll surfaces it.
    } finally {
      preparing.value = false;
      await refresh();
    }
  }

  async function prepareAsr() {
    if (asrPreparing.value) return;
    asrPreparing.value = true;
    try {
      await execute('tts.asr-prepare', {});
    } catch {
      // Same background-continuation contract as engine preparation.
    } finally {
      asrPreparing.value = false;
      await refresh();
    }
  }

  async function speak(config: Record<string, unknown>): Promise<ActionOutcome> {
    const outcome = await execute('tts.speak', { provider: provider.value, ...config });
    return outcome;
  }

  async function uploadReference(config: Record<string, unknown>): Promise<ActionOutcome> {
    const outcome = await execute('tts.reference-upload', config);
    await refresh();
    return outcome;
  }

  async function deleteReference(id: string): Promise<void> {
    await execute('tts.reference-delete', { id });
    await refresh();
  }

  async function playback(action: 'audio-pause' | 'audio-resume' | 'audio-stop'): Promise<ActionOutcome> {
    return execute(`tts.${action}`, {});
  }

  async function doctor(): Promise<Record<string, unknown>> {
    const outcome = await execute('tts.doctor', {});
    const result = outcome.result;
    if (!result || typeof result !== 'object') return {};
    return result as Record<string, unknown>;
  }

  const autoPrepare = ref(false);
  let autoPrepareArmed = true;
  const settingsValues: Record<string, unknown> = {};
  let settingsLoaded = false;

  async function persistSettings(patch: Record<string, unknown>): Promise<void> {
    if (!settingsLoaded) {
      try {
        Object.assign(settingsValues, await broker.getSettings());
        settingsLoaded = true;
      } catch {
        // The write below is still better than losing the user's new choice.
      }
    }
    Object.assign(settingsValues, patch);
    try {
      await broker.setSettings({ ...settingsValues });
    } catch {
      // Settings persistence is best-effort; the choice still applies this session.
    }
  }

  async function setProvider(value: 'supertonic' | 'reverb-tts'): Promise<void> {
    if (provider.value === value) return;
    provider.value = value;
    await persistSettings({ provider: value });
    await refresh();
  }

  async function setAutoPrepare(enabled: boolean): Promise<void> {
    autoPrepare.value = enabled;
    await persistSettings({ autoPrepare: enabled });
    if (enabled) {
      autoPrepareArmed = true;
      maybeAutoPrepareAll();
    }
  }

  async function deleteModels(target: 'supertonic' | 'reverb-tts' | 'asr'): Promise<void> {
    await execute('tts.model-delete', { target });
    await refresh();
  }

  /// Auto-preload: one switch covers every runtime. What gets loaded is
  /// whatever is already on disk — a model that was never downloaded is
  /// never fetched automatically; the way to opt a model out is deleting it.
  /// Runs once per page load, never loops on failure.
  function maybeAutoPrepareAll(): void {
    if (!autoPrepareArmed || !autoPrepare.value) return;
    autoPrepareArmed = false;
    // Every cached provider preloads: the backend keeps both resident and
    // serializes the preparations, so supertonic can serve chat while reverb
    // stays warm for special events.
    for (const id of ['supertonic', 'reverb-tts'] as const) {
      const status = engines.value[id];
      const state = status?.preparation.status;
      if (status?.cached === true && (state === 'idle' || state === 'failed')) {
        void execute('tts.prepare', { provider: id }).catch(() => {});
      }
    }
    const asrState = asr.value?.preparation.status;
    if (asr.value?.cached === true && (asrState === 'idle' || asrState === 'failed')) {
      void prepareAsr();
    }
  }

  function start() {
    unsubscribeProgress = broker.subscribe('plugin.event', (data) => {
      if (!data || typeof data !== 'object') return;
      const envelope = data as { pluginId?: unknown; eventType?: unknown; event?: unknown };
      if (envelope.pluginId !== PLUGIN_ID || envelope.eventType !== 'plugin.progress') return;
      if (!envelope.event || typeof envelope.event !== 'object') return;
      const event = envelope.event as { state?: unknown; status?: unknown; progress?: unknown; message?: unknown };
      const state = typeof event.state === 'string' ? event.state : event.status;
      if (
        state !== 'downloading'
        && state !== 'loading'
        && state !== 'ready'
        && state !== 'failed'
      ) {
        return;
      }
      liveProgress.value = {
        state,
        progress: typeof event.progress === 'number' ? event.progress : undefined,
        message: typeof event.message === 'string' ? event.message : '',
      };
      // Transitions are the moment the status actions have something new to say.
      void refresh();
    });
    void broker
      .getSettings()
      .then((values) => {
        Object.assign(settingsValues, values ?? {});
        settingsLoaded = true;
        autoPrepare.value = values?.autoPrepare === true || values?.autoPrepareAsr === true;
        if (values?.provider === 'supertonic' || values?.provider === 'reverb-tts') {
          provider.value = values.provider;
        }
      })
      .catch(() => {})
      .finally(() => {
        void refresh().finally(() => maybeAutoPrepareAll());
      });
    timer = setInterval(() => void refresh(), POLL_MS);
  }

  function stop() {
    disposed = true;
    epoch += 1;
    clearInterval(timer);
    unsubscribeProgress?.();
    broker.dispose();
  }

  onBeforeUnmount(stop);

  return {
    broker,
    transport,
    provider,
    engine,
    engines,
    asr,
    references,
    liveProgress,
    bootError,
    loaded,
    busy,
    execute,
    autoPrepare,
    setAutoPrepare,
    deleteModels,
    setProvider,
    refresh,
    prepareEngine,
    prepareAsr,
    speak,
    uploadReference,
    deleteReference,
    playback,
    doctor,
    start,
  };
}
