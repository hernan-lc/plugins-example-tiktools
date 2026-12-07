import type { PluginBroker } from './broker';
import { type TourOptions, type TourStep } from './tour';
/** One interactive guide owned by a plugin webview. The steps stay inside the
 * isolated document; only the small catalog metadata crosses the broker. */
export interface PluginGuideDefinition {
    id: string;
    title: string;
    description: string;
    labels: {
        next: string;
        back: string;
        done: string;
        skip: string;
    };
    steps: () => TourStep[];
    /** Runs immediately before each start, including host-catalog starts. */
    beforeStart?: () => void;
    options?: TourOptions;
}
export interface PluginGuideHandle {
    start(): void;
    stop(): void;
    active(): boolean;
    announce(): void;
    dispose(): void;
}
type GuideBroker = Pick<PluginBroker, 'announceGuides' | 'onTourStart' | 'watchLocale'>;
/** Registers a sandboxed plugin tour with the host catalog and starts it when
 * the host asks. Re-announcement on locale changes is owned here so plugins do
 * not duplicate guide lifecycle glue. */
export declare function registerPluginGuide(broker: GuideBroker, guide: PluginGuideDefinition): PluginGuideHandle;
export {};
