import { describe, expect, test } from 'vitest';
import { COMPATIBILITY_ENCODINGS, compatibilityEncodingOf } from '../lib/core/Compatibility';

describe('compatibilityEncodingOf', () => {
    test('accepts every canonical compatibility encoding id', () => {
        for (const id of Object.keys(COMPATIBILITY_ENCODINGS))
            expect(compatibilityEncodingOf(id)).toBe(id);
    });

    test('maps the labels reported by charset detection', () => {
        // `chardet` never reports gb2312/gbk; it reports GB18030 for everything GB.
        expect(compatibilityEncodingOf('GB18030')).toBe('gb18030');
        expect(compatibilityEncodingOf('Big5')).toBe('big5');
        expect(compatibilityEncodingOf('Shift_JIS')).toBe('shift_jis');
        expect(compatibilityEncodingOf('EUC-JP')).toBe('euc-jp');
        expect(compatibilityEncodingOf('EUC-KR')).toBe('euc-kr');
        expect(compatibilityEncodingOf('KOI8-R')).toBe('koi8-r');
        expect(compatibilityEncodingOf('windows-1251')).toBe('windows-1251');
        expect(compatibilityEncodingOf('windows-1252')).toBe('windows-1252');
    });

    test('ignores case and separators', () => {
        expect(compatibilityEncodingOf('shift-jis')).toBe('shift_jis');
        expect(compatibilityEncodingOf('SHIFT_JIS')).toBe('shift_jis');
        expect(compatibilityEncodingOf('EUC_KR')).toBe('euc-kr');
        expect(compatibilityEncodingOf(' koi8-r ')).toBe('koi8-r');
        expect(compatibilityEncodingOf('Windows-31J')).toBe('shift_jis');
    });

    test('maps legacy aliases', () => {
        expect(compatibilityEncodingOf('CP932')).toBe('shift_jis');
        expect(compatibilityEncodingOf('CP949')).toBe('euc-kr');
        expect(compatibilityEncodingOf('ISO-8859-1')).toBe('windows-1252');
        expect(compatibilityEncodingOf('latin1')).toBe('windows-1252');
        expect(compatibilityEncodingOf('Big5-HKSCS')).toBe('big5');
    });

    test('returns null for encodings compatibility mode cannot target', () => {
        expect(compatibilityEncodingOf('UTF-8')).toBeNull();
        expect(compatibilityEncodingOf('UTF-16LE')).toBeNull();
        expect(compatibilityEncodingOf('ISO-8859-2')).toBeNull();
        expect(compatibilityEncodingOf('windows-1250')).toBeNull();
        expect(compatibilityEncodingOf('ISO-2022-JP')).toBeNull();
        expect(compatibilityEncodingOf('')).toBeNull();
    });
});
