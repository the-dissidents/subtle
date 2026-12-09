import { Menu } from "@tauri-apps/api/menu";
import { Selection } from "../../frontend/Editing";
import { BasicCommands } from "../../frontend/Commands";
import { get } from "svelte/store";
import { _ } from "svelte-i18n";
import { DialogCommands } from "../../frontend/Dialogs";

export async function contextMenu() {
    const selection = Selection.entries;
    if (selection.length == 0) return;

    const menu = await Menu.new({items: [
        BasicCommands.copyMenu.toMenuItem(),
        BasicCommands.copyChannelText.toMenuItem(),
        BasicCommands.cut.toMenuItem(),
        BasicCommands.paste.toMenuItem(),
        { item: 'Separator' },
        BasicCommands.pasteText.toMenuItem(),
        { item: 'Separator' },
        BasicCommands.deleteSelection.toMenuItem(),
        { item: 'Separator' },
        BasicCommands.selectAll.toMenuItem(),
        BasicCommands.selectByChannel.toMenuItem(),
        BasicCommands.invertSelection.toMenuItem(),
        { item: 'Separator' },
        BasicCommands.insertBeforeFocus.toMenuItem(),
        BasicCommands.insertAfterFocus.toMenuItem(),
        BasicCommands.moveMenu.toMenuItem(),
        { item: 'Separator' },
        BasicCommands.connectMenu.toMenuItem(),
        { item: 'Separator' },
        {
            text: get(_)('cxtmenu.channels'),
            items: [
                BasicCommands.combineIntoOneEntry.toMenuItem(),
                BasicCommands.splitChannels.toMenuItem(),
                { item: 'Separator' },
                BasicCommands.createChannel.toMenuItem(),
                BasicCommands.replaceChannel.toMenuItem(),
                BasicCommands.exchangeChannel.toMenuItem(),
                BasicCommands.mergeChannel.toMenuItem(),
                { item: 'Separator' },
                BasicCommands.removeNewlines.toMenuItem(),
                BasicCommands.removeFormatting.toMenuItem(),
                BasicCommands.removeBlankChannels.toMenuItem(),
                { item: 'Separator' },
                BasicCommands.removeChannel.toMenuItem(),
            ]
        },
        { item: 'Separator' },
        BasicCommands.label.toMenuItem(),
        { item: 'Separator' },
        {
            text: get(_)('cxtmenu.utilities'),
            items: [
                BasicCommands.transformTimes.toMenuItem(),
                { item: 'Separator' },
                BasicCommands.sortSelectionByTime.toMenuItem(),
                BasicCommands.sortSelectionByLabel.toMenuItem(),
                { item: 'Separator' },
                BasicCommands.mergeDuplicates.toMenuItem(),
                DialogCommands.combineDialog.toMenuItem(),
                DialogCommands.combineAdvancedDialog.toMenuItem(),
                DialogCommands.splitDialog.toMenuItem(),
                BasicCommands.fixOverlap.toMenuItem(),
                { item: 'Separator' },
                DialogCommands.wordCount.toGlobalMenuItem(),
            ]
        },
    ]});
    await menu.popup();
}
