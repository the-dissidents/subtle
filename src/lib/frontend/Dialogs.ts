console.info('Dialogs loading');

import { UICommand } from "./CommandBase";
import { KeybindingManager } from "./Keybinding";

import { _, unwrapFunctionStore } from 'svelte-i18n';
import { openDialog } from "../DialogOutlet.svelte";
import { Dialog } from "../dialog";
import { Source } from "./Source.svelte";
import { Selection } from "./Editing";
const $_ = unwrapFunctionStore(_);

export class DialogHandler<TInput = void, TOutput = string> {
    showModal?: (i: TInput) => Promise<TOutput>;
}

export const DialogCommands = {
    openConfiguration: new UICommand(() => $_('category.system'),
        [ ],
    {
        name: () => $_('menu.configuration'),
        isDialog: true,
        call: () => openDialog(Dialog.configuration)
    }),
    openKeybinding: new UICommand(() => $_('category.system'),
        [ ],
    {
        name: () => $_('menu.keybinding'),
        isDialog: true,
        call: () => openDialog(Dialog.keybinding)
    }),
    reportBugs: new UICommand(() => $_('category.system'),
        [ ],
    {
        name: () => $_('menu.bug'),
        isDialog: true,
        call: () => openDialog(Dialog.bugs)
    }),
    combineDialog: new UICommand(() => $_('category.tool'),
        [],
    {
        name: () => $_('action.combine-by-matching-time'),
        isDialog: true,
        call: () => openDialog(Dialog.combine)
    }),
    combineAdvancedDialog: new UICommand(() => $_('category.tool'),
        [],
    {
        name: () => $_('action.combine-dtw'),
        isDialog: true,
        call: () => openDialog(Dialog.combineAdvanced)
    }),
    splitDialog: new UICommand(() => $_('category.tool'),
        [],
    {
        name: () => $_('action.split-by-line'),
        isDialog: true,
        isApplicable: () => Selection.size > 0,
        call: () => openDialog(Dialog.splitByLine)
    }),
    compareDialog: new UICommand(() => $_('category.tool'),
        [],
    {
        name: () => $_('action.compare-documents'),
        menuName: () => $_('cxtmenu.channel-to-compare'),
        items: () => [
            ...Source.subs.styles.map((s) => ({
                name: s.name,
                isDialog: true,
                call: () => openDialog(Dialog.compare, s)
            }))
        ]
    }),
    wordCount: new UICommand(() => $_('category.tool'),
        [],
    {
        name: () => $_('action.word-count'),
        isDialog: true,
        call: () => openDialog(Dialog.wordCount)
    })
}
KeybindingManager.register(DialogCommands);
