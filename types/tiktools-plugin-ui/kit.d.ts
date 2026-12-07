/** Declarative DOM kit for isolated plugin webviews. Unlike the host-rendered
 * manifest contract, this runs inside the sandboxed plugin document, so the
 * schema may be richer while remaining plain serializable data: plugins compose
 * inputs, selects, tabs, modals and actions instead of hand-writing markup. */
export type PluginKitValue = string | number | boolean;
export type PluginKitSettings = Record<string, unknown>;
export type PluginKitConfig = Record<string, unknown>;
export type PluginKitAction = {
    type: 'save-settings';
} | {
    type: 'execute-action';
    actionType: string;
    config?: PluginKitConfig;
} | {
    type: 'open-modal';
    target: string;
} | {
    type: 'close-modal';
    target: string;
} | {
    type: 'start-tour';
    id: string;
} | {
    type: 'emit';
    event: string;
    payload?: PluginKitConfig;
};
interface NodeBase {
    key?: string;
    label?: string;
    title?: string;
}
export type PluginKitNode = (NodeBase & {
    type: 'stack';
    children: PluginKitNode[];
}) | (NodeBase & {
    type: 'card';
    children: PluginKitNode[];
}) | (NodeBase & {
    type: 'heading';
    text: string;
    level?: 1 | 2 | 3;
}) | (NodeBase & {
    type: 'text';
    text: string;
}) | (NodeBase & {
    type: 'status';
    text: string;
    tone?: 'info' | 'ok' | 'error';
}) | (NodeBase & {
    type: 'separator';
}) | (NodeBase & {
    type: 'input';
    key: string;
    bind: string;
    inputType?: 'text' | 'url' | 'password' | 'number';
    placeholder?: string;
}) | (NodeBase & {
    type: 'textarea';
    key: string;
    bind: string;
    placeholder?: string;
    rows?: number;
}) | (NodeBase & {
    type: 'select';
    key: string;
    bind: string;
    options: Array<{
        value: string;
        label: string;
        disabled?: boolean;
    }>;
}) | (NodeBase & {
    type: 'checkbox';
    key: string;
    bind: string;
}) | (NodeBase & {
    type: 'range';
    key: string;
    bind: string;
    min?: number;
    max?: number;
    step?: number;
}) | (NodeBase & {
    type: 'button';
    key: string;
    action?: PluginKitAction;
    variant?: 'default' | 'primary' | 'danger';
}) | (NodeBase & {
    type: 'tabs';
    key: string;
    hash?: boolean;
    active?: string;
    tabs: Array<{
        id: string;
        label: string;
        children: PluginKitNode[];
    }>;
}) | (NodeBase & {
    type: 'modal';
    key: string;
    title: string;
    children: PluginKitNode[];
});
export interface PluginUiDefinition {
    nodes: PluginKitNode[];
}
export interface PluginUiKitContext {
    settings: PluginKitSettings;
    saveSettings?: (values: PluginKitSettings) => void | Promise<unknown>;
    executeAction?: (actionType: string, config: PluginKitConfig) => void | Promise<unknown>;
    startTour?: (id: string) => void;
    emit?: (event: string, payload: PluginKitConfig) => void;
}
export interface PluginUiKitHandle {
    readonly root: HTMLElement;
    readonly state: PluginKitSettings;
    updateSettings(settings: PluginKitSettings): void;
    showTab(tabsKey: string, tabId: string): void;
    openModal(key: string): void;
    closeModal(key: string): void;
    setText(key: string, text: string): void;
    destroy(): void;
}
export declare function renderPluginUi(root: HTMLElement, definition: PluginUiDefinition, context: PluginUiKitContext): PluginUiKitHandle;
export {};
