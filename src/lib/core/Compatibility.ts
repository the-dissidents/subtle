import * as z from "zod/v4-mini";

/**
 * The export encodings that compatibility mode can target. These are WHATWG encoding labels
 * understood by the backend (see `src-tauri/src/encoding.rs`).
 *
 * `gb2312` is special: WHATWG maps it to GBK, so the backend implements the original GB2312
 * repertoire separately instead of simply delegating to the GBK encoder.
 */
export const COMPATIBILITY_ENCODINGS = {
    'gb2312': 'GB2312',
    'gbk': 'GBK',
    'gb18030': 'GB18030',
    'big5': 'Big5 (HKSCS)',
    'shift_jis': 'Shift_JIS (Windows-31J)',
    'euc-jp': 'EUC-JP',
    'euc-kr': 'EUC-KR (Windows-949)',
    'windows-1251': 'Windows-1251',
    'windows-1252': 'Windows-1252',
    'koi8-r': 'KOI8-R',
 } as const;

export const CompatibilityEncodingId = z.pipe(
    z.enum(Object.keys(COMPATIBILITY_ENCODINGS)),
    z.transform((x) => x as CompatibilityEncodingId)
);

export type CompatibilityEncodingId = keyof typeof COMPATIBILITY_ENCODINGS;
