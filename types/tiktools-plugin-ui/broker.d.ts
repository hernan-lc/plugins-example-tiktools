export declare const BROKER_API_VERSION = 1;
/** Host-emitted event topics: subscribe to be notified when the host
 * frontend locale or theme changes. The event data is the new value. */
export declare const HOST_LOCALE_TOPIC = "host.locale";
export declare const HOST_THEME_TOPIC = "host.theme";
/** Host-emitted topic carrying a tour id the host catalog asked the plugin
 * to run. Subscribe before announcing guides so no start is ever lost. */
export declare const HOST_TOUR_START_TOPIC = "host.tour-start";
export interface PluginGuideInfo {
    /** Stable slug matching the tour the frame runs, lowercase letters/digits/dashes. */
    id: string;
    /** Short title in the host's current locale (re-announce on locale changes). */
    title: string;
    description: string;
    steps: number;
}
export interface ActionOptionItem {
    value: string;
    label: string;
    disabled?: boolean;
}
export type BrokerMethod = 'settings.get' | 'settings.set' | 'actions.execute' | 'options.get' | 'events.subscribe' | 'events.unsubscribe' | 'media.pick' | 'host.locale' | 'host.theme' | 'guides.announce';
export interface BrokerRequest {
    apiVersion: number;
    id: string;
    method: BrokerMethod;
    params: Record<string, unknown>;
}
export type BrokerResponse = {
    apiVersion: number;
    id: string;
    ok: true;
    result: unknown;
} | {
    apiVersion: number;
    id: string;
    ok: false;
    error: string;
};
export interface BrokerEvent {
    apiVersion: number;
    event: string;
    data: unknown;
}
export interface ActionOutcome {
    actionType: string;
    ok: boolean;
    summary: string;
    logs: string[];
    durationMs: number;
    error?: string | null;
}
export interface OptionsResult {
    options: ActionOptionItem[];
    selected: string | null;
}
export type Unsubscribe = () => void;
export interface MediaPickOptions {
    mode?: 'file' | 'directory';
    kind?: 'audio' | 'video' | 'image' | 'other';
    title?: string;
    initialDirectory?: string;
    extensions?: string[];
}
export interface MediaFileResult {
    referenceVersion: number;
    path: string;
    directory: string;
    name: string;
    extension: string;
    kind?: string;
    sizeBytes: number;
    modifiedAt?: number;
    mimeType?: string;
}
export type MediaPickResult = {
    type: 'file';
    file: MediaFileResult;
} | {
    type: 'directory';
    directory: {
        referenceVersion: number;
        path: string;
        name: string;
    };
};
export interface NativeTikTools {
    settings: {
        get(): Promise<Record<string, unknown>>;
        set(values: Record<string, unknown>): Promise<Record<string, unknown>>;
    };
    actions: {
        execute(action: string, config: Record<string, unknown>): Promise<ActionOutcome>;
    };
    options: {
        get(source: string, refresh?: boolean, context?: Record<string, unknown>): Promise<OptionsResult>;
    };
    events: {
        subscribe(topics: string[], listener: (event: string, data: unknown) => void): Unsubscribe;
    };
    media?: {
        pick(options?: MediaPickOptions): Promise<unknown>;
    };
    host: {
        locale(): Promise<string>;
        theme(): Promise<string>;
    };
}
declare global {
    interface Window {
        /** Injected by the TikTools host into plugin pages; absent in iframes. */
        tiktools?: NativeTikTools;
    }
}
export type BrokerTransport = 'native' | 'iframe' | 'unavailable';
export declare class PluginBroker {
    private readonly native;
    private readonly embedded;
    private sequence;
    private readonly pending;
    private readonly listeners;
    private readonly onMessage;
    constructor();
    dispose(): void;
    usesNativeTransport(): boolean;
    transport(): BrokerTransport;
    private handleMessage;
    private post;
    private callNative;
    getSettings(): Promise<Record<string, unknown>>;
    setSettings(values: Record<string, unknown>): Promise<Record<string, unknown>>;
    executeAction(action: string, config: Record<string, unknown>): Promise<ActionOutcome>;
    getOptions(source: string, refresh?: boolean, context?: Record<string, unknown>): Promise<OptionsResult>;
    pickMedia(options?: MediaPickOptions): Promise<MediaPickResult | null>;
    getLocale(): Promise<string>;
    getTheme(): Promise<string>;
    watchLocale(listener: (locale: string) => void): Unsubscribe;
    announceGuides(guides: PluginGuideInfo[]): void;
    onTourStart(listener: (tourId: string) => void): Unsubscribe;
    watchTheme(listener: (theme: string) => void): Unsubscribe;
    subscribe(event: string, listener: (data: unknown) => void): Unsubscribe;
}
export declare function createBrokerClient(): PluginBroker;
