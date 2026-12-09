console.info('Frontend loading');

import { tick } from "svelte";
import { DebugConfig, InputConfig } from "../config/Groups";
import { Format } from "../core/formats/SimpleFormats";
import { type SubtitleParsableFormat } from "../core/formats/Format";
import { Debug } from "@the_dissidents/tauri-debug";
import { get, readonly, writable } from "svelte/store";
import type { Attachment } from "svelte/attachments";

export type TranslatedWheelEvent = {
    isZoom: true;
    amount: number,
    isTrackpad: boolean
} | {
    isZoom: false;
    amountX: number,
    amountY: number,
    isTrackpad: boolean
};

async function parse(f: SubtitleParsableFormat, s: string | Uint8Array) {
    return (await (await f.parse(s)).decode()).subs;
}

export async function parseSubtitleSource(source: string | Uint8Array) {
    const formats: SubtitleParsableFormat[] = [Format.JSON, Format.ASS, Format.SRT, Format.STL];
    const possible: SubtitleParsableFormat[] = [];
    for (const f of formats) {
        const d = f.detect(source);
        if (d === null) possible.push(f);
        if (d === true) return await parse(f, source);
    }
    if (possible.length == 1)
        return await parse(possible[0], source);
    for (const f of possible) {
        try {
            return await parse(f, source);
        } catch (e) {
            // pass
            await Debug.debug(e);
        }
    }
    void Debug.debug('no recognized format');
    return null;
}

function isTrackpad(x: number, y: number) {
    const absx = Math.abs(x);
    const absy = Math.abs(y);
    return DebugConfig.data.mouseWheelDetection == 'multiple'
        ? (absx != 120 && absx != 100 && x != 0) || (absy != 120 && absy != 100 && y != 0)
        : Math.abs(x) < 100 && Math.abs(y) < 100;
}

export function translateWheelEvent(e: WheelEvent): TranslatedWheelEvent {
    if (e.ctrlKey) {
        // zoom. only look at Y
        const isTrackpad = e.deltaY % 1 != 0;
        return {
            isZoom: true,
            isTrackpad,
            amount: e.deltaY * (isTrackpad
                ? InputConfig.data.trackpadZoomFactor
                : InputConfig.data.mouseZoomFactor)
        };
    } else if (isTrackpad(e.deltaX, e.deltaY)) {
        // trackpad scroll
        return {
            isZoom: false,
            isTrackpad: true,
            amountX: e.deltaX * InputConfig.data.trackpadScrollFactor,
            amountY: e.deltaY * InputConfig.data.trackpadScrollFactor,
        };
    } else {
        // mouse scroll
        return {
            isZoom: false,
            isTrackpad: false,
            amountX: e.deltaX * InputConfig.data.mouseScrollFactor,
            amountY: e.deltaY * InputConfig.data.mouseScrollFactor,
        };
    }
}

export type UIFocus = (typeof UIFocusList)[number];
export const UIFocusList = [
    'EditingField',
    'Table',
    'Timeline',
    'Preview',
    'Other'
] as const;

export type StatusType = 'info' | 'error';
export type ToolboxPage = 'properties' | 'search' | 'untimed' | 'test' | 'references' | undefined;
const status = writable({ msg: 'ok', type: 'info' as StatusType });

export const Frontend = {
    modalOpenCounter: 0,
    uiFocus: writable<UIFocus>('Other'),
    // FIXME: this immediately gets overwritten by App.svelte
    toolboxFocus: writable<ToolboxPage>(),

    get status() {
        return readonly(status);
    },

    setStatus(msg: string, type: StatusType = 'info') {
        void Debug.trace('status ->', msg, type);
        status.set({ msg, type });
    },

    getUIFocus(): UIFocus {
        return get(this.uiFocus);
    },

    cancelUIFocus(f: UIFocus) {
        if (this.getUIFocus() !== f) return Debug.early();
        void tick().then(() => {
            if (this.getUIFocus() === f)
                this.uiFocus.set('Other');
        });
    }
}

export function focusablePanel(focus: UIFocus): Attachment {
    return (e) => {
        const el = e as HTMLElement;
        el.tabIndex = -1;
        el.addEventListener('focusin', () => Frontend.uiFocus.set(focus));
        el.addEventListener('focusout', (e) => {
            if (e.relatedTarget && el.contains(e.relatedTarget as Node)) return;
            Frontend.cancelUIFocus(focus);
        });
    };
}

export async function guardAsync(x: () => Promise<void>, msg: string): Promise<void>;
export async function guardAsync<T>(x: () => Promise<T>, msg: string, fallback: T): Promise<T>;

export async function guardAsync<T>(x: () => Promise<T>, msg: string, fallback?: T) {
    if (DebugConfig.data.disableTry) {
        return await x();
    } else {
        try {
            return await x();
        } catch (x) {
            Frontend.setStatus(`${msg}: ${String(x)}`, 'error');
            await Debug.info('guardAsync:', msg, x);
            return fallback;
        };
    }
}

type EnforceNotPromise<T extends () => unknown> =
    ReturnType<T> extends Promise<unknown> ? never : T;

export function guard<T extends () => void>(x: EnforceNotPromise<T>, msg: string): void;
export function guard<T extends () => unknown>(
    x: EnforceNotPromise<T>, msg: string, fallback: ReturnType<T>): ReturnType<T>;

export function guard<T>(x: () => T, msg: string, fallback?: T) {
    if (DebugConfig.data.disableTry) {
        return x();
    } else {
        try {
            return x();
        } catch (x) {
            Frontend.setStatus(`${msg}: ${String(x)}`, 'error');
            void Debug.info('guard:', msg, x);
            return fallback;
        };
    }
}
