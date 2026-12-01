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

/** Strips separators and case so that encoding labels can be compared. */
function normalizeEncodingLabel(label: string) {
    return label.toLowerCase().replaceAll(/[^a-z0-9]/g, '');
}

/**
 * Labels that refer to one of the compatibility encodings, but are not spelled
 * like its key. Charset detection (`chardet`) and encoding_rs both report
 * several encodings under multiple names.
 */
const COMPATIBILITY_ENCODING_ALIASES: Record<string, CompatibilityEncodingId> = {
    'big5hkscs': 'big5',
    'cp950': 'big5',
    'cp932': 'shift_jis',
    'sjis': 'shift_jis',
    'windows31j': 'shift_jis',
    'cp949': 'euc-kr',
    'ksc56011987': 'euc-kr',
    'windows949': 'euc-kr',
    'cp1251': 'windows-1251',
    'cp1252': 'windows-1252',
    'iso88591': 'windows-1252',
    'latin1': 'windows-1252',
    'koi8': 'koi8-r',
};

const compatibilityEncodingsByLabel = new Map<string, CompatibilityEncodingId>();

for (const id of Object.keys(COMPATIBILITY_ENCODINGS) as CompatibilityEncodingId[])
    compatibilityEncodingsByLabel.set(normalizeEncodingLabel(id), id);
for (const [label, id] of Object.entries(COMPATIBILITY_ENCODING_ALIASES))
    compatibilityEncodingsByLabel.set(label, id);

/**
 * Maps an encoding label (e.g. the one reported by charset detection) to the
 * compatibility encoding it refers to, or `null` if it is not one we can target.
 */
export function compatibilityEncodingOf(label: string): CompatibilityEncodingId | null {
    return compatibilityEncodingsByLabel.get(normalizeEncodingLabel(label)) ?? null;
}
