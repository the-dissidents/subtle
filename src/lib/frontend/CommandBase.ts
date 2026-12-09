import { Debug } from '@the_dissidents/tauri-debug';

import { type UIFocus } from "./Frontend";
import type { CommandBinding } from "./Keybinding";
import { Command } from '@the_dissidents/tauri-keybinding';

import { Menu, type MenuItemOptions, type SubmenuOptions } from "@tauri-apps/api/menu";
import { overlayMenu } from "@the_dissidents/svelte-ui";

export type CommandOptions<TState = unknown> = ({
    isDialog?: boolean,
    call: () => (TState | Promise<TState>)
} | {
    menuName?: string | (() => string),
    emptyText?: string | (() => string),
    items: CommandOptions<TState>[] | (() => CommandOptions<TState>[]),
    rememberedItem?: string,
}) & {
    name: string | (() => string),
    linkedCommand?: AnyUICommand | (() => AnyUICommand),
    isApplicable?: () => boolean,
    onDeactivate?: (state: TState) => (void | Promise<void>)
};

/** T should not be a function type */
function unwrap<T>(fv: T | (() => T)): T {
    // @ts-expect-error -- T should not be a function type
    return typeof fv === 'function' ? fv() : fv;
}

function commandOptionToMenu<T>(
    item: CommandOptions<T>, cmd: UICommand<T> | undefined,
    parents: CommandOptions<T>[], global: boolean,
): MenuItemOptions | SubmenuOptions {
    const enabled = (!global && item.isApplicable) ? item.isApplicable() : true;
    const accelerator = (cmd ?? unwrap(item.linkedCommand))?.getDisplayAccel() ?? undefined;
    return 'call' in item ? {
        text: unwrap(item.name),
        enabled, accelerator,
        action: () => {
            if (global && item.isApplicable && !item.isApplicable())
                return;

            void item.call();
            let name = unwrap(item.name);
            for (const p of parents.toReversed()) {
                Debug.assert('items' in p);
                p.rememberedItem = name;
                name = unwrap(p.name);
            }
        }
    } : {
        text: unwrap(item.name),
        enabled, accelerator,
        items: enabled
            ? [...item.menuName
                ? [{ text: unwrap(item.menuName), enabled: false }]
                : [],
               ...unwrap(item.items)
                 .map((x) => commandOptionToMenu(x, undefined, [...parents, item], global))]
            : []
    }
}

export type UICommandType = 'simple' | 'menu' | 'dialog';

// eslint-disable-next-line @typescript-eslint/no-explicit-any
export type AnyUICommand = UICommand<any>;

async function runItem<TState>(item: CommandOptions<TState>) {
    Debug.assert(!item.isApplicable || item.isApplicable?.());
    if ('items' in item) {
        const items = unwrap(item.items);
        const n = await overlayMenu(
            items.map((x) => ({
                text: unwrap(x.name),
                disabled: x.isApplicable ? !x.isApplicable() : false
            })),
            {
                title: unwrap(item.name),
                text: unwrap(item.menuName ?? ''),
                emptyText: unwrap(item.emptyText ?? ''),
                rememberedItem: item.rememberedItem
            }
        );
        if (n < 0) return null;
        item.rememberedItem = unwrap(items[n].name);
        return await runItem(items[n]);
    } else {
        return await item.call();
    }
}

export class UICommand<TState = void> extends Command<UIFocus, TState> {
    public readonly defaultBindings: readonly CommandBinding[];

    constructor(
        readonly category: () => string,
        bindings: CommandBinding[],
        private opts: CommandOptions<TState>
    ) {
        super(bindings, {
            name: opts.name,
            isApplicable: opts.isApplicable,
            onDeactivate: opts.onDeactivate,

            async call() {
                return runItem(opts);
            }
        });
        this.defaultBindings = bindings.map((x) => x.clone());
    }

    get type(): UICommandType {
        return 'call' in this.opts
            ? (this.opts.isDialog ? 'dialog' : 'simple')
            : 'menu' ;
    }

    // FIXME: using command as menu item does not update its `activated` state
    toMenuItem(): SubmenuOptions {
        return commandOptionToMenu(this.opts, this, [], false);
    }

    toGlobalMenuItem(): SubmenuOptions {
        return commandOptionToMenu(this.opts, this, [], true);
    }

    wrap(name: string | (() => string)): CommandOptions<TState> {
        return {
            ...this.opts,
            linkedCommand: this,
            name
        };
    }

    async menu() {
        if (!this.isApplicable)
            return Debug.early();

        const opt = commandOptionToMenu(this.opts, this, [], false);
        if ('items' in opt) {
            await (await Menu.new(opt)).popup();
        } else {
            await this.call();
        }
    }

    async call() {
        if (await this.start() && this.activated)
            await this.end();
    }
};
