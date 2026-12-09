import { describe, expect, test, vi } from 'vitest';

// These modules talk to Tauri as soon as they are imported.
vi.mock('@tauri-apps/api', () => ({
    path: { sep: () => '/', appConfigDir: () => Promise.resolve('/tmp') },
}));
vi.mock('@tauri-apps/plugin-os', () => ({
    type: () => 'linux', platform: () => 'linux',
    arch: () => 'x86_64', version: () => '0',
}));
vi.mock('@tauri-apps/plugin-fs', () => ({
    exists: () => Promise.resolve(true), mkdir: () => Promise.resolve(),
}));
vi.mock('@tauri-apps/api/app', () => ({ getVersion: () => Promise.resolve('0.0.0') }));
vi.mock('../lib/Debug', () => ({
    Debug: {
        assert(cond: boolean, ...rest: unknown[]) {
            if (!cond) throw new Error('assertion failed ' + rest.join(' '));
        },
        early() { /* noop */ },
        never(value: never): never { throw new Error('unreachable: ' + String(value)); },
        trace: async () => { /* noop */ },
        debug: async () => { /* noop */ },
        info: async () => { /* noop */ },
        warn: async () => { /* noop */ },
        error: async () => { /* noop */ },
    },
}));

import { Subtitles, SubtitleEntry, SubtitleStyle } from '../lib/core/Subtitles.svelte';
import { RichText } from '../lib/core/RichText';
import { ASSWriter } from '../lib/core/formats/ASS.svelte';

function makeSubs() {
    const subs = new Subtitles();
    const primary = subs.styles[0];
    const secondary = SubtitleStyle.new('secondary');
    subs.styles.push(secondary);

    const entry1 = new SubtitleEntry(0, 1);
    entry1.texts.set(primary, RichText.leaf('primary text'));
    entry1.texts.set(secondary, RichText.leaf('secondary text'));
    subs.entries.push(entry1);

    const entry2 = new SubtitleEntry(2, 3);
    entry2.texts.set(primary, RichText.leaf('more primary text'));
    subs.entries.push(entry2);

    return { subs, primary, secondary };
}

const linesWith = (output: string, prefix: string) =>
    output.split('\n').filter((line) => line.startsWith(prefix));

describe('ASSWriter.useStyles', () => {
    test('exports every style when no selection is given', () => {
        const { subs } = makeSubs();
        const output = new ASSWriter(subs).toString();

        expect(linesWith(output, 'Style: ')).toHaveLength(2);
        expect(linesWith(output, 'Dialogue: ')).toHaveLength(3);
        expect(output).toContain('primary text');
        expect(output).toContain('secondary text');
    });

    test('limits both style definitions and dialogue lines to the selection', () => {
        const { subs, secondary } = makeSubs();
        const output = new ASSWriter(subs).useStyles([secondary]).toString();

        const styleLines = linesWith(output, 'Style: ');
        expect(styleLines).toHaveLength(1);
        expect(styleLines[0].startsWith('Style: secondary,')).toBe(true);

        const dialogueLines = linesWith(output, 'Dialogue: ');
        expect(dialogueLines).toHaveLength(1);
        expect(dialogueLines[0]).toContain(',secondary,');
        expect(output).toContain('secondary text');
        expect(output).not.toContain('primary text');
    });

    test('does not emit styles that were not selected even if unused', () => {
        const { subs, primary } = makeSubs();
        const output = new ASSWriter(subs).useStyles([primary]).toString();

        expect(linesWith(output, 'Style: ')).toHaveLength(1);
        expect(output).toContain('default_0');
        expect(output).not.toContain('secondary');
    });

    test('an empty selection exports no styles and no dialogue', () => {
        const { subs } = makeSubs();
        const output = new ASSWriter(subs).useStyles([]).toString();

        expect(linesWith(output, 'Style: ')).toHaveLength(0);
        expect(linesWith(output, 'Dialogue: ')).toHaveLength(0);
    });

    test('can be cleared by passing undefined', () => {
        const { subs, secondary } = makeSubs();
        const output = new ASSWriter(subs).useStyles([secondary]).useStyles(undefined).toString();

        expect(linesWith(output, 'Style: ')).toHaveLength(2);
        expect(linesWith(output, 'Dialogue: ')).toHaveLength(3);
    });
});
