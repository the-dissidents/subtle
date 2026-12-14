import { Menu } from "@tauri-apps/api/menu";
import { Selection } from "../../frontend/Editing";
import { BasicCommands } from "../../frontend/Commands";
import { get } from "svelte/store";
import { _ } from "svelte-i18n";

export async function contextMenu() {
    const selection = Selection.entries;

    const menu = await Menu.new({items:
        selection.length == 0
    ? [
        BasicCommands.selectAll.toMenuItem(),
        BasicCommands.selectByChannel.toMenuItem(),
        BasicCommands.paste.toMenuItem(),
    ]
    : [
        BasicCommands.copyMenu.toMenuItem(),
        BasicCommands.copyChannelText.toMenuItem(),
        BasicCommands.cut.toMenuItem(),
        BasicCommands.paste.toMenuItem(),
        { item: 'Separator' },
        BasicCommands.deleteSelection.toMenuItem(),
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
                BasicCommands.removeBlankChannels.toMenuItem(),
                { item: 'Separator' },
                BasicCommands.removeChannel.toMenuItem(),
            ]
        },
        { item: 'Separator' },
        BasicCommands.label.toMenuItem(),
    ]});
    await menu.popup();
}
