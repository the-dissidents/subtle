console.info('Interface loading');

import { get } from "svelte/store";
import * as dialog from "@tauri-apps/plugin-dialog";
import * as fs from "@tauri-apps/plugin-fs";

import { ChangeType, Source } from "./Source.svelte";
import { Selection } from "./Editing";
import { Frontend, guardAsync } from "./Frontend";
import { Playback } from "./Playback";
import { MainConfig } from "../config/Groups";
import { Memorized } from "../config/MemorizedValue.svelte";
import { Basic } from "../Basic";

import { unwrapFunctionStore, _ } from 'svelte-i18n';
import { Debug } from '@the_dissidents/tauri-debug';
import { path } from "@tauri-apps/api";

import { MAPI } from "../API";
import { UICommand } from "./CommandBase";
import { CommandBinding, KeybindingManager } from "./Keybinding";

import { SubtitleUtil } from "../core/SubtitleUtil.svelte";
import { ASSSubtitles } from "../core/formats/ASS.svelte";
import { SRTSubtitles } from "../core/formats/SRT.svelte";
import { STLSubtitles } from "../core/formats/STL.svelte";
import { JSONSubtitles } from "../core/JSON.svelte";
import { Subtitles } from "../core/Subtitles.svelte";
import { Format } from "../core/formats/SimpleFormats";
import type { CompatibilityEncodingId } from "../core/Compatibility";

import { openDialog } from "../DialogOutlet.svelte";
import { Dialog } from "../dialog";
import { ImportFormatDialogs } from "../dialog/ImportFormatDialogs";

const $_ = unwrapFunctionStore(_);

const IMPORT_FILTERS = () => [
    { name: $_('filter.all-supported-formats'), extensions: ['subz', 'json', 'srt', /*'vtt',*/ 'ssa', 'ass', 'stl'] },
    { name: $_('filter.subtle-archive'), extensions: ['subz'] },
    { name: $_('filter.subtle-archive-legacy'), extensions: ['json'] },
    { name: $_('filter.srt-subtitles'), extensions: ['srt'] },
    // { name: $_('filter.vtt-subtitles'), extensions: ['vtt'] },
    { name: $_('filter.ssa-subtitles'), extensions: ['ssa', 'ass'] },
    { name: $_('filter.stl-subtitles'), extensions: ['stl'] },
];

export const MEDIA_EXTENSIONS =
    ['avi', 'mp4', 'm4v', 'mpg', 'mpv', 'ts', 'mts', 'm2ts', 'flv', 'webm', 'mkv', 'mov', 'rmvb'];

async function readFile(path: string) {
    try {
        const stats = await fs.stat(path);
        if (!stats.isFile) {
            Frontend.setStatus($_('msg.not-a-file', {values: {path}}), 'error');
            return null;
        }
        if (stats.size > 1024*1024*5 && !await dialog.ask(
            $_('msg.very-large-file-warning'), {kind: 'warning'})) return null;
    } catch {
        Frontend.setStatus($_('msg.does-not-exist', {values: {path}}), 'error');
        return null;
    }
    return guardAsync(async () => {
        return await fs.readFile(path);
    }, $_('msg.unable-to-read-file-path', {values: {path}}), null);
}

async function decodeTextFile(path: string, file: Uint8Array) {
    const decode = await MAPI.detectOrDecodeFile(path);
    if (decode !== null) {
        const decoded = await MAPI.decodeFile(path, null);
        return { text: Basic.normalizeNewlines(decoded), compatibilityMode: null };
    } else {
        const result = (await import('chardet')).analyse(file);
        const out = await openDialog(Dialog.encoding, path, file, result);
        if (!out) return null;
        return {
            text: Basic.normalizeNewlines(out.decoded),
            compatibilityMode: out.compatibilityMode,
        };
    }
}

function isZstd(bytes: Uint8Array) {
    return bytes.length >= 4
        && bytes[0] === 0x28 && bytes[1] === 0xB5
        && bytes[2] === 0x2F && bytes[3] === 0xFD;
}

export const Interface = {
    async parseSubtitleSourceInteractive(path: string, skippable?: boolean) {
        const bytes = await readFile(path);
        if (!bytes) return null;

        return guardAsync(async () => {
            if (STLSubtitles.detect(bytes)) {
                const parser = STLSubtitles.parse(bytes);
                return {
                    subs: await ImportFormatDialogs.STL(parser, skippable),
                    compatibilityMode: null,
                };
            }
            if (isZstd(bytes)) {
                const text = await MAPI.readSubz(path);
                const parser = JSONSubtitles.parse(text);
                return {
                    subs: await ImportFormatDialogs.JSON(parser, skippable),
                    compatibilityMode: null,
                };
            }

            const decoded = await decodeTextFile(path, bytes);
            if (!decoded) return null;
            const text = decoded.text;

            let subs: Subtitles | null;
            if (JSONSubtitles.detect(text)) {
                const parser = JSONSubtitles.parse(text);
                subs = await ImportFormatDialogs.JSON(parser, skippable);
            } else if (ASSSubtitles.detect(text)) {
                const parser = ASSSubtitles.parse(text);
                subs = await ImportFormatDialogs.ASS(parser, skippable);
            } else if (SRTSubtitles.detect(text) !== false) {
                const parser = SRTSubtitles.parse(text);
                subs = await ImportFormatDialogs.SRT(parser, skippable);
            } else {
                throw Error();
            }
            return { subs, compatibilityMode: decoded.compatibilityMode };
        }, $_('msg.failed-to-parse-as-subtitles-path', {values: {path}}), null);
    },

    async newFile() {
        await Source.newDocument();
        if (Playback.loaded) await Playback.close();
        Frontend.setStatus($_('msg.created-new-file'));
    },

    async openFile(file: string) {
        const name = await path.basename(file);
        await Debug.debug('parsing file', name);
        const parsed = await this.parseSubtitleSourceInteractive(file);
        if (!parsed?.subs) return;
        const { subs: newSubs, compatibilityMode } = parsed;
        if (compatibilityMode) newSubs.compatibilityMode = compatibilityMode;

        const previouslyIsEmpty = Source.fileIsEmpty;
        await Debug.debug('opening document');
        await Source.openDocument(newSubs, file);
        const data = Source.recentOpened.get().find((x) => x.name == file);
        if (data?.video) {
            await this.openVideo(data.video, data.audioStream);
        } else if (Playback.loaded && !previouslyIsEmpty)
            await Playback.close();
        Frontend.setStatus($_('msg.opened-path', {values: {path: name}}));
    },

    async openVideo(path: string, audio?: number) {
        if (Playback.loaded)
            await Playback.close();
        await guardAsync(() => Playback.load(path, audio ?? -1),
            $_('msg.error-opening-video-path', {values: {path}}));
        if (!Playback.loaded) return;

        const source = get(Source.currentFile);
        if (source != '')
            await this.saveFileData();
    },

    async warnIfNotSaved() {
        return !get(Source.fileChanged) || await dialog.confirm($_('msg.proceed-without-saving'));
    },

    async importFile(path: string) {
        const parsed = await this.parseSubtitleSourceInteractive(path);
        if (!parsed?.subs) {
            Frontend.setStatus(
                $_('msg.failed-to-parse-as-subtitles-path', {values: {path}}), 'error');
            return;
        }
        const newSubs = parsed.subs;
        const options = await openDialog(
            Dialog.importOptions, newSubs.migrated != 'text', newSubs);
        if (!options) return;

        const entries = SubtitleUtil.merge(Source.subs, newSubs, options);
        // The compatibility mode comes from the encoding dialog, not from the imported
        // document, so it applies to the document we are importing into.
        if (parsed.compatibilityMode)
            Source.subs.compatibilityMode = parsed.compatibilityMode;
        if (entries.length > 0) {
            await Selection.set(entries);
        }
        await Source.markChanged(ChangeType.General, $_('c.import-file'));
        Frontend.setStatus($_('msg.imported'));
    },

    async askExportFile(ext: string, func: (s: Subtitles) => string,
                        encoding: CompatibilityEncodingId | null) {
        const selected = await dialog.save({
            filters: [{name: $_('filter.subtitle-file'), extensions: [ext]}]});
        if (typeof selected != 'string') return;
        await Source.exportTo(selected, func(Source.subs), encoding);
    },

    async askOpenFile() {
        const path = await dialog.open({multiple: false, filters: IMPORT_FILTERS()});
        if (typeof path != 'string') return null;
        return path;
    },

    async askOpenVideo() {
        const selected = await dialog.open({multiple: false,
            filters: [
                { name: $_('filter.video-file'), extensions: MEDIA_EXTENSIONS },
                { name: $_('filter.all'), extensions: ['*'] }
            ]});
        if (typeof selected != 'string') return;
        await this.openVideo(selected);
    },

    async askSaveFile(saveAs = false) {
        let file = get(Source.currentFile);
        if (file == '' || saveAs || Source.subs.migrated != 'none') {
            const selected = await dialog.save({
                filters: [
                    { name: $_('filter.subtle-archive'), extensions: ['subz'] },
                    { name: $_('filter.subtle-archive-legacy'), extensions: ['json'] }
                ],
                defaultPath: file ?? undefined
            });
            if (typeof selected != 'string') return;
            file = selected;
        }
        Source.onSubtitleWillSave.dispatch(true);
        const text = Format.JSON.write(Source.subs).toString();
        const saved = await Source.saveTo(file, text,
            /\.subz$/i.test(file) ? 'compressed' : 'plain');
        if (saved) {
            await this.saveFileData();
            Source.subs.migrated = 'none';
        }
        Source.startAutoSave();
    },

    async savePublicConfig() {
        await guardAsync(() => MainConfig.save(), $_('msg.error-saving-public-config'));
    },

    async closeVideo() {
        const file = get(Source.currentFile);
        await Playback.close();
        const entry = Source.recentOpened.get().find((x) => x.name == file);
        if (entry) {
            entry.video = undefined;
            entry.audioStream = undefined;
        }
        await Memorized.save();
    },

    async saveFileData() {
        const file = get(Source.currentFile);
        Debug.assert(file !== '');
        const entry = Source.recentOpened.get().find((x) => x.name == file);
        if (entry) {
            entry.video = Playback.player?.source;
            entry.audioStream = Playback.player?.currentAudioStream;
        }
        await Memorized.save();
    }
}

export const InterfaceCommands = {
    newFile: new UICommand(() => $_('category.document'),
        [ CommandBinding.from(['CmdOrCtrl+N']) ],
    {
        name: () => $_('menu.new-file'),
        call: async () => {
            if (await Interface.warnIfNotSaved())
                await Interface.newFile();
        }
    }),
    openMenu: new UICommand(() => $_('category.document'),
        [ CommandBinding.from(['CmdOrCtrl+O']), ],
    {
        name: () => $_('menu.open'),
        items: () => {
            const paths = Source.recentOpened.get();
            return [
                {
                    name: () => $_('cxtmenu.other-file'),
                    isDialog: true,
                    async call() {
                        if (await Interface.warnIfNotSaved()) {
                            const path = await Interface.askOpenFile();
                            if (!path) return;
                            await Interface.openFile(path);
                            Source.startAutoSave();
                        }
                    },
                },
                ...(paths.length == 0 ? [
                    {
                        name: $_('cxtmenu.no-recent-files'),
                        isApplicable: () => false,
                        call() {}
                    }
                    ] : paths.map((x) => ({
                        name: '[...]/' + x.name.split(Basic.pathSeparator)
                            .slice(-2).join(Basic.pathSeparator),
                        async call() {
                            if (await Interface.warnIfNotSaved())
                                await Interface.openFile(x.name);
                        }
                    }))
                ),
            ]
        }
    }),
    openVideo: new UICommand(() => $_('category.document'),
        [ CommandBinding.from(['CmdOrCtrl+Shift+O']), ],
    {
        name: () => $_('menu.open-video'),
        isDialog: true,
        call: () => Interface.askOpenVideo()
    }),
    closeVideo: new UICommand(() => $_('category.document'),
        [ ],
    {
        name: () => $_('menu.close-video'),
        isApplicable: () => Playback.loaded,
        call: () => Playback.close()
    }),
    import: new UICommand(() => $_('category.document'),
        [ CommandBinding.from(['CmdOrCtrl+I']), ],
    {
        name: () => $_('menu.import'),
        isDialog: true,
        call: async () => {
            const path = await Interface.askOpenFile();
            if (!path) return;
            await Interface.importFile(path);
        }
    }),
    exportASS: new UICommand(() => $_('category.document'),
        [ ],
    {
        name: () => $_('menu.export-ass'),
        isDialog: true,
        call: () => openDialog(Dialog.exportASS)
    }),
    exportSRTPlaintext: new UICommand(() => $_('category.document'),
        [ ],
    {
        name: () => $_('menu.export-srt-plaintext'),
        isDialog: true,
        call: async () => {
            const result = await openDialog(Dialog.exportText);
            if (!result) return;
            await Interface.askExportFile(result.ext, () => result.content,
                result.compatibilityMode);
        }
    }),
    exportMenu: new UICommand(() => $_('category.document'),
        [ ],
    {
        name: () => $_('menu.export'),
        items: [
            {
                name: () => 'ASS',
                call: (): Promise<void> => InterfaceCommands.exportASS.call()
            },
            {
                name: () => $_('cxtmenu.srt-plaintext'),
                call: (): Promise<void> => InterfaceCommands.exportSRTPlaintext.call()
            }
        ]
    }),
    save: new UICommand(() => $_('category.document'),
        [ CommandBinding.from(['CmdOrCtrl+S']), ],
    {
        name: () => $_('action.save'),
        call: () => Interface.askSaveFile()
    }),
    saveAs: new UICommand(() => $_('category.document'),
        [ CommandBinding.from(['CmdOrCtrl+Shift+S']), ],
    {
        name: () => $_('menu.save-as'),
        isDialog: true,
        call: () => Interface.askSaveFile(true)
    }),
}
KeybindingManager.register(InterfaceCommands);
