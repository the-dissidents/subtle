import {
    CommandBinding as GenericCommandBinding,
    KeybindingManager as GenericKeybindingManager,
    KeyBinding,
    ModifierKeys,
    type ModifierKey,
} from '@the_dissidents/tauri-keybinding';
import { Basic } from '../Basic';
import { Frontend, UIFocusList, type UIFocus } from './Frontend';
import { type AnyUICommand } from './CommandBase';

import { _, unwrapFunctionStore } from 'svelte-i18n';
const $_ = unwrapFunctionStore(_);

export { KeyBinding, ModifierKeys, type ModifierKey };

class CommandBindingImpl extends GenericCommandBinding<UIFocus> {
    override clone(): CommandBindingImpl {
        return new CommandBindingImpl(
            this.sequence.map((x) => x.clone()),
            this.contexts ? new Set(this.contexts) : undefined,
        );
    }
}

export type CommandBinding = CommandBindingImpl;

export const CommandBinding = Object.assign(CommandBindingImpl, {
    from(
        exprs: string[],
        ctxs?: UIFocus[],
        options: { primaryModifier?: 'Meta' | 'Control' } = {},
    ): CommandBinding {
        return GenericCommandBinding.from<UIFocus>(exprs, ctxs, {
            primaryModifier: Basic.ctrlKey,
            ...options,
        });
    },
});

function formatSequence(sequence: KeyBinding[]) {
    return sequence.map((x) => x.toString()).join(' ');
}

export const KeybindingManager = new GenericKeybindingManager<UIFocus, AnyUICommand>({
    contexts: UIFocusList,
    getContext: () => Frontend.getUIFocus(),
    isDisabled: () => Frontend.modalOpenCounter > 0,
    onChordNotFound: (sequence) => {
        Frontend.setStatus($_('msg.hotkey-not-found', {
            values: { key: formatSequence(sequence) },
        }), 'error');
    },
    onChordWaiting: (sequence) => {
        Frontend.setStatus($_('msg.waiting-for-chord-after-pressing', {
            values: { key: formatSequence(sequence) },
        }));
    },
});
