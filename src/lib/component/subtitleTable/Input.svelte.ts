import { Debug } from "@the_dissidents/tauri-debug";
import type { CanvasManager } from "../../CanvasManager";
import { SubtitleEntry } from "../../core/Subtitles.svelte";

import { Editing, getSelectMode, Selection, SelectMode } from "../../frontend/Editing";
import { ChangeCause, Source } from "../../frontend/Source.svelte";
import { Playback } from "../../frontend/Playback";
import { Frontend } from "../../frontend/Frontend";

import type { TableLayout, ChannelLayout } from "./Layout.svelte";
import { TableConfig } from "./Config";

import { _ } from 'svelte-i18n';
import { contextMenu } from "./Menu";

import type MessagePopup from "./MessagePopup.svelte";

export const SubtitleTableHandle = {
    processDoubleClick: undefined as (undefined | (() => Promise<void>)),
};

export class TableInput {
    private manager: CanvasManager;
    private currentChannel?: ChannelLayout;

    private currentLine = -1;
    private autoScrollY = 0;
    private lastAnimateFrameTime = -1;

    constructor(
        private layout: TableLayout,
        private popup: MessagePopup,
    ) {
        this.manager = layout.manager;
        this.manager.onMouseMove.bind(this, (ev) => this.#onMouseMove(ev));
        this.manager.onMouseDown.bind(this, (ev) => this.#onMouseDown(ev));
        this.manager.onDrag.bind(this, (x, y) => this.#onDrag(x, y));
        this.manager.onDragEnd.bind(this, () => this.#onDragEnd());

        Editing.onSelectionChanged.bind(this, () => this.manager.requestRender());

        Editing.onKeepEntryAtPosition.bind(this, async (ent, old) => {
            if (this.manager.dragType !== 'none') return;

            const posNew = layout.lineMap.get(ent);
            const posOld = layout.lineMap.get(old);
            if (posNew === undefined || posOld === undefined) {
                // Debug.warn('?!row', ent, old);
                return;
            }
            const sy = (posNew.line - posOld.line) * layout.lineHeight + this.manager.scroll[1];
            await layout.manager.setScroll({y: sy})
            Editing.onKeepEntryInView.dispatch(ent);
        });

        Editing.onKeepEntryInView.bind(this, async (ent) => {
            // otherwise dragging outside/auto scrolling becomes unusable
            if (this.manager.dragType !== 'none') return;

            if (ent instanceof SubtitleEntry) {
                const pos = layout.lineMap.get(ent);
                if (pos === undefined) {
                    // Debug.warn('?!row', ent);
                    return;
                }
                const sy = Math.max(
                    (pos.line + pos.height + 1) * layout.lineHeight
                        - this.manager.size[1] / this.manager.scale,
                    Math.min(this.manager.scroll[1], pos.line * layout.lineHeight));
                await this.manager.setScroll({y: sy})
                this.manager.requestRender();
            } else {
                const sy = this.manager.contentRect.b - this.manager.size[1] / this.manager.scale;
                await this.manager.setScroll({y: sy})
                this.manager.requestRender();
            }
        });

        SubtitleTableHandle.processDoubleClick = () => this.#handleDoubleClick();

        Source.onSubtitleObjectReload.bind(this, (newFile) => {
            const state = Source.subs.metadata.uiState;
            if (!state || !newFile) return;
            // eslint-disable-next-line @typescript-eslint/no-misused-promises
            requestAnimationFrame(async () => {
                if (state.tableScrollIndex >= layout.entries.length) return;
                const entryLayout = layout.entries[state.tableScrollIndex];
                await this.manager.setScroll({y: entryLayout.line * layout.lineHeight})
                this.manager.requestRender();
            })
        });
        Source.onSubtitleWillSave.bind(this, () => {
            const i = this.#getLineFromOffset(0);
            const result = layout.entries.findIndex((x) => x.line > i);
            Source.subs.metadata.uiState.tableScrollIndex = Math.max(0, result);
        });

        this.manager.canvas.addEventListener('dblclick', () => void this.#handleDoubleClick());
        this.manager.canvas.addEventListener('contextmenu', (ev) => {
            ev.preventDefault();
            void contextMenu();
        });
    }

    focus() {
        Frontend.uiFocus.set('Table');
    }

    async #handleDoubleClick() {
        this.focus();

        if (Selection.isVirtualEntry) {
            if (TableConfig.data.doubleClickStartEdit)
            await Editing.startEditingNewVirtualEntry();
        } else if (Selection.focusedEntry) {
            const focused = Selection.focusedEntry;
            switch (TableConfig.data.doubleClickPlaybackBehavior) {
                case 'none': break;
                case 'seek':
                    await Playback.setPosition(focused.start);
                    break;
                case 'play':
                    await Playback.forceSetPosition(focused.start);
                    if (Playback.loaded) await Playback.play(true);
                    break;
                default:
                    Debug.never(<never>TableConfig.data.doubleClickPlaybackBehavior);
            }
            if (TableConfig.data.doubleClickStartEdit)
                Editing.startEditingFocusedEntry();
        }
    }

    #getLineFromOffset(y: number) {
        return (y / this.manager.scale + this.manager.scroll[1] - this.layout.headerHeight)
            / this.layout.lineHeight;
    }

    #getTextFromLineIndex(i: number) {
        let result: [ChannelLayout, SubtitleEntry] | [undefined, undefined] = [undefined, undefined];
        if (this.layout.totalLines < i) return result;
        outer: for (const entryLayout of this.layout.entries) {
            for (const text of entryLayout.texts) {
                if (text.line > i) break outer;
                result = [text, entryLayout.entry];
            }
        }
        return result;
    }

    #onMouseMove(ev: MouseEvent) {
        if (ev.offsetY < this.layout.headerHeight / this.manager.scale) return;

        const [cx, _cy] = this.manager.convertPosition('offset', 'canvas', ev.offsetX, ev.offsetY);
        const channelColumnStart = this.layout.channelColumns[0].layout?.position ?? Infinity;
        const currentChannel = cx > channelColumnStart
            ? this.#getTextFromLineIndex(this.#getLineFromOffset(ev.offsetY))?.[0]
            : undefined;

        if (currentChannel !== this.currentChannel) {
            this.currentChannel = currentChannel;
            if (this.popup.openState())
                this.popup.close!();

            if (currentChannel !== undefined
            && (currentChannel.failed.length > 0 || currentChannel.diagnostics.length > 0))
            {
                Debug.assert(currentChannel !== undefined);
                const [left, top] = this.manager.convertPosition('canvas', 'client',
                    channelColumnStart,
                    currentChannel.line * this.layout.lineHeight + this.layout.headerHeight);
                this.popup.open!({
                    text: currentChannel.content,
                    failedFilters: currentChannel.failed,
                    diagnostics: currentChannel.diagnostics,
                }, {
                    left, top, width: 0,
                    height: currentChannel.height * 0.5 * this.layout.lineHeight / this.manager.scale
                });
            }
        }
    }

    async #onMouseDown(ev: MouseEvent) {
        this.focus();
        // don't do anything if mouse is within header area
        if (ev.offsetY < this.layout.headerHeight / this.manager.scale) return;

        if (ev.button == 0) {
            this.currentLine = this.#getLineFromOffset(ev.offsetY);
            if (this.currentLine > this.layout.totalLines) {
                await Editing.selectVirtualEntry();
                return;
            } else {
                const [_, entry] = this.#getTextFromLineIndex(this.currentLine);
                if (entry) await Editing.toggleEntry(entry, getSelectMode(ev), ChangeCause.UIList);
            }
        }
    }

    #requestAutoScroll() {
        const doAutoScroll = async () => {
            if (this.autoScrollY == 0) {
                this.lastAnimateFrameTime = -1;
                return;
            }
            const time = performance.now();
            await this.manager.setScroll({ y: this.manager.scroll[1]
                + this.autoScrollY * (time - this.lastAnimateFrameTime) * 0.001 });
            this.lastAnimateFrameTime = time;

            const line = this.#getLineFromOffset((this.autoScrollY < 0) ? 0 : this.manager.size[1]);
            if (line != this.currentLine && this.layout.entries.length > 0) {
                this.currentLine = line;
                const [_, entry] = this.#getTextFromLineIndex(line);
                if (entry) await Editing.selectEntry(entry, SelectMode.Sequence);
            }

            this.manager.requestRender();
            requestAnimationFrame(() => void doAutoScroll());
        }
        if (this.lastAnimateFrameTime < 0)
            this.lastAnimateFrameTime = performance.now();
        requestAnimationFrame(() => void doAutoScroll());
    }

    async #onDrag(_: number, offsetY: number) {
        function powWithSign(x: number, y: number) {
            return Math.sign(x) * Math.pow(Math.abs(x), y);
        }

        // auto scroll if pointing outside
        const speed = TableConfig.data.autoScrollSpeed;
        const exponent = TableConfig.data.autoScrollExponent;
        if (offsetY < this.layout.headerHeight) {
            if (this.autoScrollY == 0) this.#requestAutoScroll();
            this.autoScrollY = powWithSign((offsetY - this.layout.headerHeight) * speed, exponent);
        } else if (offsetY > this.manager.size[1]) {
            if (this.autoScrollY == 0) this.#requestAutoScroll();
            this.autoScrollY = powWithSign((offsetY - this.manager.size[1]) * speed, exponent);
        } else {
            this.autoScrollY = 0;
        }

        const line = this.#getLineFromOffset(offsetY);
        if (line != this.currentLine && this.layout.entries.length > 0) {
            this.currentLine = line;
            const [_, entry] = this.#getTextFromLineIndex(line);
            // if the drag happens within one entry it's not a real sequence selection,
            // but this will behave identically to SelectMode.Multiple so no need for
            // specialization
            if (entry) await Editing.selectEntry(entry, SelectMode.Sequence);
        }
    }

    #onDragEnd() {
        this.autoScrollY = 0;
    }
}
