import { describe, it, expect, vi } from 'vitest';

vi.mock('@tauri-apps/api', () => ({
    path: {
        sep: () => '/',
        appConfigDir: () => Promise.resolve('/tmp/subtle-test'),
    },
}));

vi.mock('@tauri-apps/api/app', () => ({
    getVersion: () => Promise.resolve('0.0.0-test'),
}));

vi.mock('@tauri-apps/plugin-os', () => ({
    type: () => 'macos',
    platform: () => 'macos',
    arch: () => 'aarch64',
    version: () => '15.0.0',
}));

vi.mock('@tauri-apps/plugin-fs', () => ({
    exists: () => Promise.resolve(true),
    mkdir: () => Promise.resolve(),
}));

vi.mock('@tauri-apps/plugin-log', () => ({
    trace: () => Promise.resolve(),
    debug: () => Promise.resolve(),
    info: () => Promise.resolve(),
    warn: () => Promise.resolve(),
    error: () => Promise.resolve(),
}));

vi.mock('@tauri-apps/plugin-dialog', () => ({
    message: () => Promise.resolve(),
}));

import { ASSParser, ASSWriter } from '../lib/core/formats/ASS.svelte';
import { JSONSubtitles } from '../lib/core/JSON.svelte';
import { SubtitleEntry } from '../lib/core/Subtitles.svelte';
import { WrapStyle } from '../lib/details/TextLayout';

describe('ASS WrapStyle, Layer, and YCbCr Matrix round-trip', () => {
    it('preserves WrapStyle: 2, YCbCr Matrix: TV.709, and per-channel Layer 0/1/2 across ASS and JSON round-trips', () => {
        const sample = `[Script Info]
ScriptType: v4.00+
WrapStyle: 2
YCbCr Matrix: TV.709
PlayResX: 1920
PlayResY: 1080

[V4+ Styles]
Format: Name, Fontname, Fontsize, PrimaryColor, SecondaryColour, OutlineColor, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding
Style: EN_HOST,Arial,51,&H00FFFFFF,&H000000FF,&H00000000,&HFF000000,0,0,0,0,100,100,0,0,1,3.6,0,2,135,135,83,1
Style: ZH_HOST,GenRyuMin2 TW,72,&H00FFFFFF,&H000000FF,&H00000000,&HFF000000,-1,0,0,0,100,100,0,0,1,3.8,0,2,135,135,142,1
Style: ZH_NOTE,GenRyuMin2 TW,42,&H00FFFFFF,&H000000FF,&H00393939,&HFF000000,-1,0,0,0,100,100,0,0,1,2.5,0,2,135,135,24,1

[Events]
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text
Dialogue: 0,0:00:00.08,0:00:02.64,EN_HOST,,0,0,0,,Hello
Dialogue: 1,0:00:00.08,0:00:02.64,ZH_HOST,,0,0,0,,你好
Dialogue: 2,0:00:00.08,0:00:02.64,ZH_NOTE,,0,0,0,,注释
`;
        const { subs, messages } = new ASSParser(sample).decode();
        expect(messages).toEqual([]);
        expect(subs.metadata.ycbcrMatrix).toBe('TV.709');
        expect(subs.styles.every((s) => s.wrapStyle === WrapStyle.NoWrap)).toBe(true);
        const byName = new Map(subs.styles.map((s) => [s.name, s]));
        expect(byName.get('EN_HOST')!.defaultLayer).toBe(0);
        expect(byName.get('ZH_HOST')!.defaultLayer).toBe(1);
        expect(byName.get('ZH_NOTE')!.defaultLayer).toBe(2);
        expect(subs.entries.map((e) => e.getLayer([...e.texts.keys()][0]))).toEqual([0, 1, 2]);

        const combined = new SubtitleEntry(3, 5);
        combined.texts.set(byName.get('ZH_HOST')!, '爱德华派！');
        combined.texts.set(byName.get('EN_HOST')!, 'Team Edward');
        subs.entries.push(combined);

        const exportedASS = new ASSWriter(subs).toString();
        expect(exportedASS).toContain('YCbCr Matrix: TV.709');
        expect(exportedASS).toContain('WrapStyle: 2');
        expect(exportedASS).not.toContain('{\\q2}');
        expect(exportedASS).toContain('Dialogue: 0,00:00:00.08,00:00:02.64,EN_HOST,,0,0,0,,Hello');
        expect(exportedASS).toContain('Dialogue: 1,00:00:00.08,00:00:02.64,ZH_HOST,,0,0,0,,你好');
        expect(exportedASS).toContain('Dialogue: 2,00:00:00.08,00:00:02.64,ZH_NOTE,,0,0,0,,注释');
        expect(exportedASS).toContain('Dialogue: 1,00:00:03.00,00:00:05.00,ZH_HOST,,0,0,0,,爱德华派！');
        expect(exportedASS).toContain('Dialogue: 0,00:00:03.00,00:00:05.00,EN_HOST,,0,0,0,,Team Edward');

        const savedJSON = JSONSubtitles.write(subs).toString();
        const loaded = JSONSubtitles.parse(savedJSON).decode();
        expect(loaded.subs.metadata.ycbcrMatrix).toBe('TV.709');
        expect(loaded.subs.styles.every((s) => s.wrapStyle === WrapStyle.NoWrap)).toBe(true);
        const loadedByName = new Map(loaded.subs.styles.map((s) => [s.name, s]));
        expect(loadedByName.get('ZH_HOST')!.defaultLayer).toBe(1);
        expect(loaded.subs.entries.slice(0, 3).map((e) => e.getLayer([...e.texts.keys()][0]))).toEqual([0, 1, 2]);
        expect(loaded.subs.entries[3].getLayer(loadedByName.get('ZH_HOST')!)).toBe(1);
        expect(loaded.subs.entries[3].getLayer(loadedByName.get('EN_HOST')!)).toBe(0);
    });

    it('defaults missing YCbCr Matrix to None and missing Layer in legacy JSON to 0', () => {
        const sample = `[Script Info]
ScriptType: v4.00+
YCbCr Matrix: TV.709

[V4+ Styles]
Format: Name, Fontname, Fontsize, PrimaryColor, SecondaryColour, OutlineColor, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding
Style: MAIN,Arial,48,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,0,0,0,0,100,100,0,0,1,2,0,2,80,80,50,1

[Events]
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text
Dialogue: 2,0:00:01.00,0:00:02.00,MAIN,,0,0,0,,Hello
`;
        const { subs } = new ASSParser(sample).decode();
        expect(subs.metadata.ycbcrMatrix).toBe('TV.709');
        expect(subs.entries[0].getLayer(subs.styles[0])).toBe(2);

        const saved = JSON.parse(JSONSubtitles.write(subs).toString());
        delete saved.metadata.ycbcrMatrix;
        for (const style of saved.styles) delete style.defaultLayer;
        for (const entry of saved.entries) {
            delete entry.layer;
            delete entry.layers;
        }

        const loaded = JSONSubtitles.parse(JSON.stringify(saved)).decode();
        expect(loaded.subs.metadata.ycbcrMatrix).toBe('None');
        expect(loaded.subs.entries[0].getLayer(loaded.subs.styles[0])).toBe(0);
    });
});
