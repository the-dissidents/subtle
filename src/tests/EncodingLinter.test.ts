import { expect, test, beforeAll } from 'vitest';
import { addMessages, init } from 'svelte-i18n';
import en from '../locales/en.json';
import { UnsupportedCharacterLinter } from '../lib/linter/Encoding';

beforeAll(() => {
    addMessages('en', en);
    void init({ fallbackLocale: 'en', initialLocale: 'en' });
});

test('reports characters outside the encodable set', () => {
    const linter = new UnsupportedCharacterLinter('GB2312', new Set([0x41, 0x4E2D]));
    const diags = linter.check('A中镕');

    expect(diags).toHaveLength(1);
    expect(diags[0].start).toBe(2);
    expect(diags[0].to).toBe(3);
    expect(diags[0].type).toBe('encoding');
});

test('uses UTF-16 offsets for supplementary characters', () => {
    const linter = new UnsupportedCharacterLinter('GB2312', new Set([0x41]));
    const diags = linter.check('A𠀀A');

    expect(diags).toHaveLength(1);
    expect(diags[0].start).toBe(1);
    expect(diags[0].to).toBe(3);
});

test('does nothing when the encoding supports all Unicode', () => {
    const linter = new UnsupportedCharacterLinter('GB18030', null);
    expect(linter.check('A𠀀镕')).toHaveLength(0);
});

test('counts distinct unsupported characters', () => {
    const linter = new UnsupportedCharacterLinter('GB2312', new Set([0x41, 0x4E2D]));
    const chars = linter.unsupportedCharacters('A中镕镕𠀀');

    expect(chars.get('镕')).toBe(2);
    expect(chars.get('𠀀')).toBe(1);
    expect(chars.size).toBe(2);
    expect(chars.has('A')).toBe(false);
});

test('reports no unsupported characters when the encoding supports all Unicode', () => {
    const linter = new UnsupportedCharacterLinter('GB18030', null);
    expect(linter.unsupportedCharacters('A𠀀镕').size).toBe(0);
});
