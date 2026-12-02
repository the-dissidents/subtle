console.info('Source loading');

import { Debug } from "@the_dissidents/tauri-debug";
import { Subtitles } from "../core/Subtitles.svelte";
import type { CompatibilityEncodingId } from "../core/Compatibility";
import { Format } from "../core/formats/SimpleFormats";
import { InterfaceConfig } from "../config/Groups";
import { Memorized } from "../config/MemorizedValue.svelte";
import { EventHost } from "@the_dissidents/svelte-ui";

import { Editing, Selection } from "./Editing";
import { Frontend, guardAsync } from "./Frontend";
import { UICommand } from "./CommandBase";
import { CommandBinding, KeybindingManager } from "./Keybinding";

import * as fs from "@tauri-apps/plugin-fs";
import { basename, join } from '@tauri-apps/api/path';
import { derived, get, readonly, writable } from "svelte/store";
import * as z from "zod/v4-mini";

import { TimelineHandle } from "../component/timeline/Input.svelte";
import { MAPI } from "../API";
import { _ } from 'svelte-i18n';

export type Snapshot = {
    currentVersion: number, // -1 means not saved
    description: string
};

export enum ChangeCause {
    UIForm,
    UIList,
    Action,
    Timeline
}

export enum ChangeType {
    InPlace,
    Times,     // i.e. renderer needs to re-sort
    Order,
    Filter,
    LintProfile,
    StyleDefinitions,
    General,   // TODO: this is unclear
    Metadata
}

function readSnapshot(s: Snapshot, archive: string) {
    void Debug.trace('loading snapshot', s.description,
        get(currentVersion), s.currentVersion, get(savedVersion));

    Selection.clearSync();
    Source.subs = Format.JSON.parse(archive).decode().subs;
    currentVersion.set(s.currentVersion);

    // currently we treat this as a near-full reload
    Source.onSubtitleObjectReload.dispatch(false);
}

function autosaveTimestamp(now: Date = new Date()): string {
    const year = now.getFullYear();
    const month = String(now.getMonth() + 1).padStart(2, '0'); // 月份从 0 开始
    const day = String(now.getDate()).padStart(2, '0');

    const hours = String(now.getHours()).padStart(2, '0');
    const minutes = String(now.getMinutes()).padStart(2, '0');
    const seconds = String(now.getSeconds()).padStart(2, '0');

    // 格式：YYYYMMDD_HHMMSS
    return `${year}${month}${day}_${hours}${minutes}${seconds}`;
}

async function doAutoSave() {
    if (isEmpty) return;

    if (lastAutosaveVersion === get(currentVersion)) {
        await Debug.info('no change since last autosave');
        return;
    }; // only autosave when changed

    await guardAsync(async () => {
        if (!await fs.exists('autosave', { baseDir: fs.BaseDirectory.AppLocalData }))
            await fs.mkdir('autosave', { baseDir: fs.BaseDirectory.AppLocalData });
        const currentFile = get(Source.currentFile);
        const autoSaveName =
            (currentFile == '' ? 'untitled' : await basename(currentFile, '.json'))
            + '_' + autosaveTimestamp() + '.json';
        Source.onSubtitleWillSave.dispatch(true);

        const savingVersion = get(currentVersion);
        const text = Format.JSON.write(Source.subs).toString();
        await fs.writeTextFile(
            await join('autosave', autoSaveName), text,
            { baseDir: fs.BaseDirectory.AppLocalData });
        lastAutosaveVersion = savingVersion;

        await Debug.info('autosaved', currentFile ?? '<untitled>');
        Frontend.setStatus(get(_)('msg.autosave-complete', {values: {time: new Date().toLocaleTimeString(),}}));
    }, get(_)('msg.autosave-failed'));
}

async function cleanAutosave() {
    if (!await fs.exists('autosave', { baseDir: fs.BaseDirectory.AppLocalData }))
        return;

    const maxAge = InterfaceConfig.data.keepAutosaveFor * 1000 * 60 * 60 * 24;
    if (maxAge <= 0) return;
    const regex = /^.+_(\d{8}_\d{6})\.json$/;
    const old = autosaveTimestamp(new Date(Date.now() - maxAge));
    await guardAsync(async () => {
        const entries = await fs.readDir(
            'autosave', { baseDir: fs.BaseDirectory.AppLocalData });
        for (const {name, isFile} of entries) {
            if (!isFile) return;
            const match = regex.exec(name);
            if (match && match[1] < old) {
                await fs.remove(await join('autosave', name),
                    { baseDir: fs.BaseDirectory.AppLocalData });
                await Debug.trace('cleaned autosave:', name);
            }
        }
    }, get(_)('msg.failed-to-clean-autosave'));
}

const zFileSaveState = z.object({
    name: z.string(),
    video: z.optional(z.string()),
    audioStream: z.optional(z.int()),
});

const recentOpened = Memorized.$('recentOpened', z.array(zFileSaveState), []);
const currentFile = writable('');
// const fileChanged = writable(false);

const savedVersion = writable(0);
const currentVersion = writable(0);
let lastAutosaveVersion = 0;

derived([currentVersion, savedVersion], ([a, b]) => console.log(a, b));

let intervalId = 0;
let isEmpty = true;

let undoStack = [] as Snapshot[];
let redoStack = [] as Snapshot[];

async function pushRecent(file: string) {
    const got = recentOpened.get();
    const i = got.findIndex((x) => x.name == file);
    if (i >= 0)
        got.unshift(...got.splice(i, 1));
    else
        got.unshift({name: file});
    while (got.length > InterfaceConfig.data.nRecentOpened)
        got.pop();
    await Memorized.save();
}

// The document object is replaced wholesale by `openDocument` and `readSnapshot`,
// so the reference itself must be reactive: readers such as the toolbar read
// `Source.subs.<field>` in templates and would otherwise stay subscribed to the
// `$state` fields of a stale `Subtitles` instance forever.
// `$state.raw` is intentional: the contents are already reactive through the
// `$state` class fields of `Subtitles`, and a deep proxy would change object
// identity (`indexOf`, `Map`/`WeakSet` keys) for every reader.
let subs = $state.raw(new Subtitles());

export const Source = {
    get subs() { return subs; },
    set subs(value: Subtitles) { subs = value; },

    get currentFile() { return readonly(currentFile); },
    get fileChanged() { return derived([currentVersion, savedVersion], ([a, b]) => a != b) },
    get fileIsEmpty() { return isEmpty; },
    get recentOpened() { return recentOpened; },

    onUndoBufferChanged: new EventHost(),
    onSubtitlesChanged: new EventHost<[type: ChangeType]>(),
    onSubtitleObjectReload: new EventHost<[newFile: boolean]>(),
    onSubtitleViewChanged: new EventHost<[]>(),
    onSubtitleWillSave: new EventHost<[disk: boolean]>(),

    async init() {
        await this.newDocument();
    },

    markChangedNonSaving() {
        currentVersion.update((x) => x + 1);
        isEmpty = false;
    },

    async markChanged(type: ChangeType, description: string) {
        await Debug.trace('marking change:', ChangeType[type], description);

        Editing.editChanged = false;
        // TODO: why?
        Editing.isEditingVirtualEntry.set(false);

        Source.onSubtitleWillSave.dispatch(true);
        undoStack.push({ currentVersion: get(currentVersion), description });
        redoStack = [];
        await MAPI.pushHistory(Format.JSON.write(this.subs).toString());

        currentVersion.update((x) => x + 1);
        isEmpty = false;

        this.onUndoBufferChanged.dispatch();
        this.onSubtitlesChanged.dispatch(type);
    },

    canUndo() { return undoStack.length > 1; },
    canRedo() { return redoStack.length > 0; },

    async undo() {
        if (!this.canUndo()) {
            Frontend.setStatus(get(_)('msg.nothing-to-undo'), 'error');
            return false;
        }
        const top = undoStack.pop()!;
        redoStack.push(top);
        const snap = undoStack.at(-1)!;
        Debug.assert(!!snap);
        readSnapshot(snap, await MAPI.readUndo());
        this.onUndoBufferChanged.dispatch();
        Frontend.setStatus(get(_)('msg.undone', {values: {op: top.description}}), 'info');
        return true;
    },

    async redo() {
        if (!this.canRedo()) {
            Frontend.setStatus(get(_)('msg.nothing-to-redo'), 'error');
            return false;
        }
        const top = redoStack.pop()!;
        undoStack.push(top);
        readSnapshot(top, await MAPI.readRedo());
        this.onUndoBufferChanged.dispatch();
        Frontend.setStatus(get(_)('msg.redone', {values: {op: top.description}}), 'info');
        return true;
    },

    async newDocument() {
        await Source.openDocument(new Subtitles());
        isEmpty = true;
        savedVersion.set(0);
        currentVersion.set(0);
    },

    async openDocument(newSubs: Subtitles, path: string = '') {
        if (path !== '') await pushRecent(path);
        await Selection.clear();
        this.subs = newSubs;

        currentFile.set(
            (newSubs.migrated !== 'none'
                && newSubs.migrated !== 'olderVersion') ? '' : path);

        isEmpty = false;

        savedVersion.set(0);
        lastAutosaveVersion = 0;
        currentVersion.set(newSubs.migrated == 'olderVersion' ? 1 : 0);

        undoStack = [{
            currentVersion: get(currentVersion),
            description: 'You should NOT see this unless there is a bug'
        }];
        redoStack = [];
        await MAPI.clearHistory(Format.JSON.write(this.subs).toString());

        this.onSubtitleObjectReload.dispatch(true);
        this.onSubtitlesChanged.dispatch(ChangeType.General);
        this.onUndoBufferChanged.dispatch();
    },

    /**
     * Writes `text` to `file`. A non-null `encoding` writes the legacy compatibility
     * encoding instead of UTF-8; the export dialogs verify up front that every character
     * can be represented, so an 'unmappable' result here means the charset information
     * went stale between the check and the write.
     */
    async exportTo(file: string, text: string,
                   encoding: CompatibilityEncodingId | null) {
        return guardAsync(async () => {
            if (encoding) {
                const result = await MAPI.writeFileEncoded(file, text, encoding);
                switch (result.type) {
                    case 'ok':
                        break;
                    case 'unmappable':
                        await Debug.warn('unmappable characters when exporting:',
                            result.data);
                        return false;
                    case 'error':
                        throw new Error(result.data);
                    default:
                        Debug.never(result);
                }
            } else {
                await fs.writeTextFile(file, text);
            }

            Frontend.setStatus(get(_)('msg.exported-to-file', {values: {file}}));
            return true;
        }, get(_)('msg.error-when-writing-to-file', {values: {file}}), false);
    },

    async saveTo(file: string, text: string, method: 'compressed' | 'plain') {
        return guardAsync(async () => {
            const savingVersion = get(currentVersion);
            switch (method) {
                case "compressed":
                    await MAPI.writeSubz(file, text);
                    break;
                case "plain":
                    await fs.writeTextFile(file, text);
                    break;
                default:
                    Debug.never(method);
            }

            Frontend.setStatus(get(_)('msg.saved-to-file', {values: {file}}));
            savedVersion.set(savingVersion);
            lastAutosaveVersion = savingVersion;

            if (file != get(this.currentFile)) {
                await pushRecent(file);
                currentFile.set(file);
            }
            await cleanAutosave();
            return true;
        }, get(_)('msg.error-when-writing-to-file', {values: {file}}), false);
    },

    startAutoSave() {
        let first = true;
        if (intervalId) {
            clearInterval(intervalId);
        }
        if (InterfaceConfig.data.autosaveInterval <= 0) {
            return; // autosave is disabled
        }
        intervalId = setInterval(async () => {
            if (first) {
                first = false;
                return; // skip the first interval to avoid immediate autosave
            }
            await doAutoSave();
        }, InterfaceConfig.data.autosaveInterval * 1000 * 60);
    }
}

export const SourceCommands = {
    undo: new UICommand(() => get(_)('category.document'),
        [ CommandBinding.from(['CmdOrCtrl+Z'], ['Table', 'Timeline']),
          CommandBinding.from(['CmdOrCtrl+Alt+Z']) ],
    {
        name: () => get(_)('menu.undo'),
        call: async () => {
            if (TimelineHandle.isDuringAction())
                await TimelineHandle.interruptAction();
            else
                await Source.undo();
        }
    }),
    redo: new UICommand(() => get(_)('category.document'),
        [ CommandBinding.from(['CmdOrCtrl+Shift+Z'], ['Table', 'Timeline']),
          CommandBinding.from(['CmdOrCtrl+Alt+Shift+Z']) ],
    {
        name: () => get(_)('menu.redo'),
        call: async () => {
            if (!TimelineHandle.isDuringAction())
                await Source.redo();
        }
    }),
}
KeybindingManager.register(SourceCommands);
