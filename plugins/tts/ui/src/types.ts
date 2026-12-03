/** Structured results mirror the plugin's Rust action responses; the wire is
 * camelCase JSON, validated at the boundary with narrow readers. */

export interface PreparationStatus {
  status: 'idle' | 'downloading' | 'loading' | 'ready' | 'failed';
  progress?: number;
  error?: string;
}

export interface EngineStatus {
  provider: string;
  ready: boolean;
  cached: boolean;
  voices: string[];
  preparation: PreparationStatus;
}

export interface AsrStatus {
  ready: boolean;
  cached: boolean;
  preparation: PreparationStatus;
}

export interface VoiceReference {
  id: string;
  name: string;
  transcript: string;
  language: string;
  duration: number;
  bytes: number;
  createdAt: number;
  source: string;
  path: string;
}

export interface ActionOutcome {
  actionType?: string;
  ok: boolean;
  summary: string;
  error?: string | null;
  result?: unknown;
}

export function asRecord(value: unknown): Record<string, unknown> | null {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return null;
  return value as Record<string, unknown>;
}

export function readPreparation(value: unknown): PreparationStatus {
  const record = asRecord(value);
  const status = typeof record?.status === 'string' ? record.status : 'idle';
  const progress = typeof record?.progress === 'number' ? record.progress : undefined;
  const error = typeof record?.error === 'string' ? record.error : undefined;
  return {
    status: (['idle', 'downloading', 'loading', 'ready', 'failed'].includes(status)
      ? status
      : 'idle') as PreparationStatus['status'],
    progress,
    error,
  };
}

export function readEngineStatus(value: unknown): EngineStatus | null {
  const record = asRecord(value);
  if (!record) return null;
  return {
    provider: typeof record.provider === 'string' ? record.provider : 'supertonic',
    ready: record.ready === true,
    cached: record.cached === true,
    voices: Array.isArray(record.voices)
      ? record.voices.filter((voice): voice is string => typeof voice === 'string')
      : [],
    preparation: readPreparation(record.preparation),
  };
}

export function readAsrStatus(value: unknown): AsrStatus | null {
  const record = asRecord(value);
  if (!record) return null;
  return {
    ready: record.ready === true,
    cached: record.cached === true,
    preparation: readPreparation(record.preparation),
  };
}

export function readReferences(value: unknown): VoiceReference[] {
  const record = asRecord(value);
  const items = Array.isArray(record?.references) ? record.references : [];
  const references: VoiceReference[] = [];
  for (const item of items) {
    const entry = asRecord(item);
    if (!entry || typeof entry.id !== 'string' || typeof entry.name !== 'string') continue;
    references.push({
      id: entry.id,
      name: entry.name,
      transcript: typeof entry.transcript === 'string' ? entry.transcript : '',
      language: typeof entry.language === 'string' ? entry.language : '',
      duration: typeof entry.duration === 'number' ? entry.duration : 0,
      bytes: typeof entry.bytes === 'number' ? entry.bytes : 0,
      createdAt: typeof entry.createdAt === 'number' ? entry.createdAt : 0,
      source: typeof entry.source === 'string' ? entry.source : '',
      path: typeof entry.path === 'string' ? entry.path : '',
    });
  }
  return references;
}

export function readStrings(value: unknown): string[] {
  if (!Array.isArray(value)) return [];
  return value.filter((item): item is string => typeof item === 'string');
}
