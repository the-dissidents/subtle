import { get } from "svelte/store";
import { PublicConfigGroup } from '../../config/PublicConfig.svelte';
import { UICommand } from '../../frontend/CommandBase';
import { Editing, Selection } from '../../frontend/Editing';
import { CommandBinding, KeybindingManager } from '../../frontend/Keybinding';
import { Debug } from "@the_dissidents/tauri-debug";
import { unbindEvents } from '@the_dissidents/svelte-ui';
import { Playback } from '../../frontend/Playback';
import { ChangeType, Source } from '../../frontend/Source.svelte';

import { _, unwrapFunctionStore } from 'svelte-i18n';
import { SubtitleEntry, type SubtitleStyle } from "../../core/Subtitles.svelte";
import { TimelineHandle } from "./Input.svelte";
import { MediaPlayerInterface } from "../preview/MediaPlayer";
const $_ = unwrapFunctionStore(_);

export const TimelineConfig = new PublicConfigGroup(
    () => get(_)('config.timeline'),
    null, 1,
{
    fontSize: {
        localizedName: () => get(_)('config.font-size'),
        type: 'number',
        bounds: [5, null],
        default: 12
    },
    waveformResolution: {
        localizedName: () => get(_)('config.waveform-resolution'),
        description: () => get(_)('config.waveform-resolution-d'),
        type: 'number',
        bounds: [50, 800],
        default: 700
    },
    showKeyframes: {
        localizedName: () => get(_)('config.show-keyframes'),
        type: 'boolean',
        description: () => get(_)('config.show-keyframes-d'),
        default: true
    },
    pageScrollOnPlayback: {
        localizedName: () => get(_)('config.page-scroll-on-playback'),
        description: () => get(_)('config.page-scroll-on-playback-d'),
        type: 'boolean',
        default: false
    },
    mouseWheelHorizontalScroll: {
        localizedName: () => get(_)('config.wheel-horizontal-scroll'),
        description: () => get(_)('config.wheel-horizontal-scroll-d'),
        type: 'boolean',
        default: false
    },
    dragSeamArea: {
        localizedName: () => get(_)('config.seam-area-size'),
        type: 'number',
        description: () => get(_)('config.seam-area-size-d'),
        bounds: [1, 15],
        default: 2
    },
    dragResizeArea: {
        localizedName: () => get(_)('config.resize-area-size'),
        type: 'number',
        description: () => get(_)('config.resize-area-size-d'),
        bounds: [1, 15],
        default: 6
    },
    snapDistance: {
        localizedName: () => get(_)('config.snap-distance'),
        type: 'number',
        description: () => get(_)('config.snap-distance-d'),
        bounds: [1, 10],
        default: 5
    },
    multiselectDragReference: {
        localizedName: () => get(_)('config.multiselect-drag-reference'),
        type: 'dropdown',
        options: {
            whole: { localizedName: () => get(_)('config.whole-of-selection') },
            eachStyleofWhole: { localizedName: () => get(_)('config.each-style-of-selection') },
            one: { localizedName: () => get(_)('config.the-entry-under-the-mouse') }
        },
        default: 'eachStyleofWhole'
    },
    showDebug: {
        localizedName: () => get(_)('config.show-debug-info'),
        type: 'boolean',
        default: true
    },
});

async function makeHoldToCreate<T>(other: UICommand<T>) {
    if (other.activated)
        await other.end();
    const style = Editing.activeChannel;
    Debug.assert(!!style);
    const pos = Playback.position;
    const entry = Editing.insertAtTime(pos, pos, style);
    MediaPlayerInterface.onPlayback.bind(entry,
        (newpos) => { entry.end = Math.max(entry.end, newpos) });
    return [entry, style] as const;
}

export const TimelineCommands = {
    holdToCreateEntry1: new UICommand(() => $_('category.timeline'),
        [ CommandBinding.from(['J'], ['Timeline']) ],
    {
        name: () => $_('action.hold-to-create-entry-1'),
        isApplicable: () => Playback.isPlaying && !!Editing.activeChannel,
        call: (): Promise<readonly [SubtitleEntry, SubtitleStyle]> =>
            makeHoldToCreate(TimelineCommands.holdToCreateEntry2),
        onDeactivate: async ([entry, style]) => {
            unbindEvents(entry);
            if (get(Editing.useUntimedForNewEntires))
                await Editing.fillWithFirstLineOfUntimed(entry, style);
            await Source.markChanged(ChangeType.Times, $_('c.hold-to-create-entry'));
        }
    }),
    holdToCreateEntry2: new UICommand(() => $_('category.timeline'),
        [ CommandBinding.from(['K'], ['Timeline']) ],
    {
        name: () => $_('action.hold-to-create-entry-2'),
        isApplicable: () => Playback.isPlaying && !!Editing.activeChannel,
        call: (): Promise<readonly [SubtitleEntry, SubtitleStyle]> =>
            makeHoldToCreate(TimelineCommands.holdToCreateEntry1),
        onDeactivate: async ([entry, style]) => {
            unbindEvents(entry);
            if (get(Editing.useUntimedForNewEntires))
                await Editing.fillWithFirstLineOfUntimed(entry, style);
            await Source.markChanged(ChangeType.Times, $_('c.hold-to-create-entry'));
        }
    }),
    moveWholeStartTo: new UICommand(() => $_('category.timeline'),
        [ CommandBinding.from(['CmdOrCtrl+['], ['Timeline']) ],
    {
        name: () => $_('action.move-whole-start-time-to-cursor'),
        isApplicable: () => Selection.size > 0,
        async call() {
            const selection = Selection.entries;
            const start = Math.min(...selection.map((x) => x.start));
            const delta = start - Playback.position;
            selection.forEach((x) => {
                x.start -= delta;
                x.end -= delta;
            });
            await Source.markChanged(ChangeType.Times, $_('action.move-whole-start-time-to-cursor'));
        }
    }),
    moveWholeEndTo: new UICommand(() => $_('category.timeline'),
        [ CommandBinding.from(['CmdOrCtrl+]'], ['Timeline']) ],
    {
        name: () => $_('action.move-whole-end-time-to-cursor'),
        isApplicable: () => Selection.size > 0,
        async call() {
            const selection = Selection.entries;
            const end = Math.max(...selection.map((x) => x.end));
            const delta = end - Playback.position;
            selection.forEach((x) => {
                x.start -= delta;
                x.end -= delta;
            });
            await Source.markChanged(ChangeType.Times, $_('action.move-whole-end-time-to-cursor'));
        }
    }),
    setStart: new UICommand(() => $_('category.timeline'),
        [ CommandBinding.from(['['], ['Timeline']) ],
    {
        name: () => $_('action.set-start-time-to-cursor'),
        isApplicable: () => !!Selection.focusedEntry,
        async call() {
            const focus = Selection.focusedEntry;
            Debug.assert(!!focus);
            if (focus.end > Playback.position) {
                focus.start = Playback.position;
                await Source.markChanged(ChangeType.Times, $_('action.set-start-time-to-cursor'));
            }
        }
    }),
    setEnd: new UICommand(() => $_('category.timeline'),
        [ CommandBinding.from([']'], ['Timeline']) ],
    {
        name: () => $_('action.set-end-time-to-cursor'),
        isApplicable: () => !!Selection.focusedEntry,
        async call() {
            const focus = Selection.focusedEntry;
            Debug.assert(!!focus);
            if (focus.start < Playback.position) {
                focus.end = Playback.position;
                await Source.markChanged(ChangeType.Times, $_('action.set-end-time-to-cursor'));
            }
        }
    }),
    selectMode: new UICommand(() => $_('category.timeline'),
        [ CommandBinding.from(['A'], ['Timeline']) ],
    {
        name: () => $_('action.open-select-tool'),
        call: () => TimelineHandle.currentMode.set('select')
    }),
    createMode: new UICommand(() => $_('category.timeline'),
        [ CommandBinding.from(['D'], ['Timeline']) ],
    {
        name: () => $_('action.open-create-tool'),
        call: () => TimelineHandle.currentMode.set('create')
    }),
    splitMode: new UICommand(() => $_('category.timeline'),
        [ CommandBinding.from(['C'], ['Timeline']) ],
    {
        name: () => $_('action.open-split-tool'),
        call: () => TimelineHandle.currentMode.set('split')
    }),
};
KeybindingManager.register(TimelineCommands);
