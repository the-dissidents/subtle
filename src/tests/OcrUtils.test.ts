import { describe, expect, test, vi } from 'vitest';

vi.mock('@tauri-apps/api', () => ({
    path: { sep: () => '/', appConfigDir: () => Promise.resolve('/tmp') },
}));
vi.mock('@tauri-apps/plugin-os', () => ({
    type: () => 'windows', platform: () => 'windows',
    arch: () => 'x86_64', version: () => '10',
}));
vi.mock('@tauri-apps/plugin-fs', () => ({
    exists: () => Promise.resolve(true), mkdir: () => Promise.resolve(),
}));
vi.mock('@tauri-apps/api/app', () => ({ getVersion: () => Promise.resolve('0.0.0') }));

import type { StreamDescription } from '../lib/bindings/StreamDescription';
import type { OcrAnchor } from '../lib/bindings/OcrAnchor';
import type { OcrCue } from '../lib/bindings/OcrCue';
import type { OcrRect } from '../lib/bindings/OcrRect';
import type { OcrImpression } from '../lib/bindings/OcrImpression';
import {
    clampOcrRoi,
    DEFAULT_OCR_ROI,
    getBitmapSubtitleStreams,
    isBitmapSubtitleCodec,
    isOcrSupportedPlatform,
    OCR_EXTRA_STYLE_NAME,
    ocrCuesToSubtitles,
    ocrRegionStyleName,
} from '../lib/core/OcrUtils';
import { RichText } from '../lib/core/RichText';
import { SubtitleStyle } from '../lib/core/Subtitles.svelte';
import {
    createRegion,
    nextRegionStyleName,
    regionAnchors,
    regionStyleError,
    replaceRegionsFromAnchors,
} from '../lib/dialog/OcrDialog/regions';

describe('OcrUtils', () => {
    test('detects VobSub and bitmap subtitle streams while excluding soft text tracks', () => {
        expect(isBitmapSubtitleCodec('dvd_subtitle')).toBe(true);
        expect(isBitmapSubtitleCodec('S_VOBSUB')).toBe(true);
        expect(isBitmapSubtitleCodec('hdmv_pgs_subtitle')).toBe(true);
        expect(isBitmapSubtitleCodec('subrip')).toBe(false);
        expect(isBitmapSubtitleCodec('ass')).toBe(false);
        expect(isBitmapSubtitleCodec(null)).toBe(false);

        const streams: StreamDescription[] = [
            { index: 0, type: 'video', codecId: 'h264', languageCode: 'und' },
            { index: 1, type: 'audio', codecId: 'aac', languageCode: 'jpn' },
            { index: 2, type: 'subtitle', codecId: 'ass', languageCode: 'chi' },
            { index: 3, type: 'subtitle', codecId: 'dvd_subtitle', languageCode: 'jpn' },
        ];

        const bitmapTracks = getBitmapSubtitleStreams(streams);
        expect(bitmapTracks).toHaveLength(1);
        expect(bitmapTracks[0].index).toBe(3);
    });

    test('disables OCR only on Intel macOS builds', () => {
        expect(isOcrSupportedPlatform('macos', 'aarch64')).toBe(true);
        expect(isOcrSupportedPlatform('macos', 'x86_64')).toBe(false);
        expect(isOcrSupportedPlatform('windows', 'x86_64')).toBe(true);
        expect(isOcrSupportedPlatform('linux', 'x86_64')).toBe(true);
    });

    test('clamps ROI coordinates safely within normalized [0, 1] frame bounds', () => {
        const clamped = clampOcrRoi({ x: -0.2, y: 0.9, width: 1.4, height: 0.3 });
        expect(clamped.x).toBe(0);
        expect(clamped.width).toBe(1);
        expect(clamped.y + clamped.height).toBeLessThanOrEqual(1.00001);
        expect(DEFAULT_OCR_ROI.y).toBeGreaterThan(0.7);
    });

    function impression(r: number, g: number, b: number, height = 0.04): OcrImpression {
        return { color: { r, g, b }, outlineColor: null, height };
    }

    function rect(
        text: string,
        x: number,
        y: number,
        width: number,
        height: number,
        confidence = 0.99,
        imp: OcrImpression | null = null,
    ): OcrRect {
        return { x, y, width, height, text, confidence, impression: imp };
    }

    function cue(start: number, end: number, rects: OcrRect[], track = 0): OcrCue {
        return { start, end, track, rects };
    }

    const manualAnchor: OcrAnchor[] = [
        { x: 0, y: 0.8, width: 1, height: 0.2, hitCount: 0 },
    ];
    const bilingualAnchors: OcrAnchor[] = [
        { x: 0.08, y: 0.845, width: 0.84, height: 0.052, hitCount: 40 },
        { x: 0.08, y: 0.897, width: 0.84, height: 0.035, hitCount: 40 },
    ];

    function channelText(subs: NonNullable<ReturnType<typeof ocrCuesToSubtitles>>, index: number, name: string) {
        const style = subs.styles.find((s) => s.name === name);
        expect(style).toBeDefined();
        const value = subs.entries[index].texts.get(style!);
        return value === undefined ? undefined : RichText.toString(value);
    }

    test('routes each anchor track into its own REGION_n style channel', () => {
        const subs = ocrCuesToSubtitles([
            cue(1.0, 2.0, [rect('你好', 0.46, 0.855, 0.08, 0.040)], 0),
            cue(1.0, 2.0, [rect('Hello', 0.48, 0.899, 0.04, 0.026)], 1),
        ], 0.9, bilingualAnchors);
        expect(subs!.entries).toHaveLength(1);
        expect(subs!.styles.map((s) => s.name)).toEqual([
            ocrRegionStyleName(0),
            ocrRegionStyleName(1),
        ]);
        expect(channelText(subs!, 0, ocrRegionStyleName(0))).toBe('你好');
        expect(channelText(subs!, 0, ocrRegionStyleName(1))).toBe('Hello');
        expect(subs!.entries[0].start).toBeCloseTo(1.0, 3);
        expect(subs!.entries[0].end).toBeCloseTo(2.0, 3);
    });

    test('pairs bilingual lines when one track starts slightly later', () => {
        const subs = ocrCuesToSubtitles([
            cue(5.7, 8.7, [rect('大家知道', 0.454, 0.856, 0.091, 0.04)], 0),
            cue(6.77, 8.7, [rect('Does anyoneknow', 0.448, 0.898, 0.102, 0.026)], 1),
        ], 0.9, bilingualAnchors);
        expect(subs!.entries).toHaveLength(1);
        expect(channelText(subs!, 0, ocrRegionStyleName(0))).toBe('大家知道');
        expect(channelText(subs!, 0, ocrRegionStyleName(1))).toBe('Does anyoneknow');
        expect(subs!.entries[0].start).toBeCloseTo(5.7, 3);
        expect(subs!.entries[0].end).toBeCloseTo(8.7, 3);
    });

    test('routes rects outside all anchor regions into EXTRA', () => {
        const subs = ocrCuesToSubtitles([
            cue(1.0, 2.0, [
                rect('你好', 0.46, 0.855, 0.08, 0.040),
                rect('* disclaimer', 0.01, 0.95, 0.50, 0.026),
            ], 0),
        ], 0.9, bilingualAnchors);
        expect(subs!.styles.map((s) => s.name)).toContain(OCR_EXTRA_STYLE_NAME);
        expect(channelText(subs!, 0, ocrRegionStyleName(0))).toBe('你好');
        expect(channelText(subs!, 0, OCR_EXTRA_STYLE_NAME)).toBe('* disclaimer');
    });

    test('separates differently styled background text into the single EXTRA bucket', () => {
        const white = impression(254, 254, 254);
        const red = impression(220, 40, 40);
        const cues: OcrCue[] = [];
        for (let i = 0; i < 10; i++) {
            cues.push(cue(i + 1, i + 1.8, [
                rect(`main ${i}`, 0.40, 0.855, 0.20, 0.043, 0.99, white),
            ], 0));
        }
        cues.push(cue(20, 21, [
            rect('red background', 0.40, 0.855, 0.20, 0.043, 0.99, red),
            rect('missing impression', 0.40, 0.855, 0.20, 0.043, 0.99, null),
        ], 0));
        const subs = ocrCuesToSubtitles(cues, 0.9, bilingualAnchors);
        expect(subs!.styles.map((s) => s.name)).toEqual([
            ocrRegionStyleName(0),
            OCR_EXTRA_STYLE_NAME,
        ]);
        expect(subs!.entries).toHaveLength(11);
        expect(channelText(subs!, 0, ocrRegionStyleName(0))).toBe('main 0');
        expect(channelText(subs!, 10, ocrRegionStyleName(0))).toBeUndefined();
        expect(channelText(subs!, 10, OCR_EXTRA_STYLE_NAME)).toBe('red background\nmissing impression');
    });

    test('merges same-style stacked lines across anchor bands into one multi-line channel', () => {
        const white = impression(254, 254, 254);
        const subs = ocrCuesToSubtitles([
            cue(1.0, 2.0, [rect('第一行', 0.40, 0.855, 0.20, 0.042, 0.99, white)], 0),
            cue(1.0, 2.0, [rect('second line', 0.40, 0.899, 0.20, 0.042, 0.99, white)], 1),
        ], 0.9, bilingualAnchors);
        expect(subs!.styles.map((s) => s.name)).toEqual([ocrRegionStyleName(0)]);
        expect(subs!.entries).toHaveLength(1);
        expect(channelText(subs!, 0, ocrRegionStyleName(0))).toBe('第一行\nsecond line');
    });

    test('keeps differently sized bilingual lines in separate channels', () => {
        const white = impression(254, 254, 254);
        const subs = ocrCuesToSubtitles([
            cue(1.0, 2.0, [rect('你好', 0.46, 0.855, 0.08, 0.043, 0.99, white)], 0),
            cue(1.0, 2.0, [rect('Hello', 0.48, 0.899, 0.04, 0.031, 0.99, white)], 1),
        ], 0.9, bilingualAnchors);
        expect(subs!.styles.map((s) => s.name)).toEqual([
            ocrRegionStyleName(0),
            ocrRegionStyleName(1),
        ]);
        expect(channelText(subs!, 0, ocrRegionStyleName(0))).toBe('你好');
        expect(channelText(subs!, 0, ocrRegionStyleName(1))).toBe('Hello');
    });

    test('collapses all background styles and out-of-anchor lines into one EXTRA style', () => {
        const white = impression(254, 254, 254);
        const red = impression(220, 40, 40);
        const blue = impression(40, 80, 220);
        const cues: OcrCue[] = [];
        for (let i = 0; i < 10; i++) {
            cues.push(cue(i + 1, i + 1.8, [
                rect(`main ${i}`, 0.40, 0.855, 0.20, 0.043, 0.99, white),
            ], 0));
        }
        cues.push(cue(20, 21, [rect('red', 0.40, 0.855, 0.20, 0.043, 0.99, red)], 0));
        cues.push(cue(21, 22, [rect('blue', 0.40, 0.855, 0.20, 0.043, 0.99, blue)], 0));
        cues.push(cue(22, 23, [rect('corner', 0.01, 0.95, 0.30, 0.026, 0.99, white)], 0));
        const subs = ocrCuesToSubtitles(cues, 0.9, bilingualAnchors);
        expect(subs!.styles.map((s) => s.name)).toEqual([
            ocrRegionStyleName(0),
            OCR_EXTRA_STYLE_NAME,
        ]);
        expect(subs!.entries).toHaveLength(13);
        expect(channelText(subs!, 10, OCR_EXTRA_STYLE_NAME)).toBe('red');
        expect(channelText(subs!, 11, OCR_EXTRA_STYLE_NAME)).toBe('blue');
        expect(channelText(subs!, 12, OCR_EXTRA_STYLE_NAME)).toBe('corner');
    });

    test('maps regions to an existing style and a newly created style', () => {
        const white = impression(254, 254, 254);
        const existing = SubtitleStyle.new('Existing');
        const subs = ocrCuesToSubtitles([
            cue(1.0, 2.0, [rect('你好', 0.46, 0.855, 0.08, 0.043, 0.99, white)], 0),
            cue(1.0, 2.0, [rect('Hello', 0.48, 0.899, 0.04, 0.031, 0.99, white)], 1),
        ], 0.9, bilingualAnchors, [
            { type: 'use', style: existing },
            { type: 'new', name: 'NewStyle' },
        ]);
        expect(subs!.styles).toContain(existing);
        expect(subs!.styles.map((style) => style.name)).toEqual(['Existing', 'NewStyle']);
        expect(channelText(subs!, 0, 'Existing')).toBe('你好');
        expect(channelText(subs!, 0, 'NewStyle')).toBe('Hello');
    });

    test('merges regions that create the same new style name', () => {
        const white = impression(254, 254, 254);
        const subs = ocrCuesToSubtitles([
            cue(1.0, 2.0, [rect('第一行', 0.40, 0.855, 0.20, 0.042, 0.99, white)], 0),
            cue(1.0, 2.0, [rect('second line', 0.40, 0.899, 0.20, 0.042, 0.99, white)], 1),
        ], 0.9, bilingualAnchors, [
            { type: 'new', name: 'Shared' },
            { type: 'new', name: 'Shared' },
        ]);
        expect(subs!.styles.map((style) => style.name)).toEqual(['Shared']);
        expect(subs!.entries).toHaveLength(1);
        expect(channelText(subs!, 0, 'Shared')).toBe('第一行\nsecond line');
    });

    test('routes background clusters to EXTRA when regions use explicit style mappings', () => {
        const white = impression(254, 254, 254);
        const red = impression(220, 40, 40);
        const cues: OcrCue[] = [];
        for (let i = 0; i < 10; i++) {
            cues.push(cue(i + 1, i + 1.8, [
                rect(`main ${i}`, 0.40, 0.855, 0.20, 0.043, 0.99, white),
            ], 0));
        }
        cues.push(cue(20, 21, [rect('red background', 0.40, 0.855, 0.20, 0.043, 0.99, red)], 0));
        const subs = ocrCuesToSubtitles(cues, 0.9, bilingualAnchors, [
            { type: 'new', name: 'Main' },
            { type: 'new', name: 'Unused' },
        ]);
        expect(subs!.styles.map((style) => style.name)).toEqual([
            'Main',
            OCR_EXTRA_STYLE_NAME,
        ]);
        expect(channelText(subs!, 0, 'Main')).toBe('main 0');
        expect(channelText(subs!, 10, OCR_EXTRA_STYLE_NAME)).toBe('red background');
    });

    test('keeps a manual region in one style while filtering rects', () => {
        const subs = ocrCuesToSubtitles([
            cue(1.0, 1.2, [
                rect(' hello ', 0.40, 0.855, 0.20, 0.040),
                rect('PR', 0.49, 0.965, 0.02, 0.026),
                rect('PR', 0.49, 0.965, 0.02, 0.026),
            ]),
            cue(1.2, 2.0, [
                rect('hello', 0.40, 0.855, 0.20, 0.040),
                rect('PR', 0.49, 0.965, 0.02, 0.026),
                rect('PR', 0.49, 0.965, 0.02, 0.026),
            ]),
        ], 0.6, manualAnchor);
        expect(subs!.entries).toHaveLength(1);
        expect(channelText(subs!, 0, ocrRegionStyleName(0))).toBe('hello\nPR\nPR');
        expect(subs!.entries[0].start).toBeCloseTo(1.0, 3);
        expect(subs!.entries[0].end).toBeCloseTo(2.0, 3);
    });

    test('drops low-confidence rects and empty cues', () => {
        const subs = ocrCuesToSubtitles([
            cue(1.0, 2.0, [rect('kept', 0.45, 0.855, 0.10, 0.04)]),
            cue(2.1, 2.5, [rect('   ', 0.45, 0.855, 0.10, 0.04)]),
            cue(3.0, 4.0, [rect('low', 0.45, 0.855, 0.10, 0.04, 0.59)]),
        ], 0.6, manualAnchor);
        expect(subs!.entries).toHaveLength(1);
        expect(channelText(subs!, 0, ocrRegionStyleName(0))).toBe('kept');
    });

    test('prefers the fuller variant when merging punctuation and spacing variants', () => {
        const subs = ocrCuesToSubtitles([
            cue(1.0, 2.0, [rect('ofunprecedented force.', 0.35, 0.89, 0.30, 0.03)]),
            cue(2.0, 3.0, [rect('of unprecedented force.', 0.35, 0.89, 0.30, 0.03)]),
            cue(3.0, 4.0, [rect('On the American side', 0.35, 0.89, 0.30, 0.03)]),
            cue(4.0, 5.0, [rect('On the American side.', 0.35, 0.89, 0.30, 0.03)]),
        ], 0.5, manualAnchor);
        expect(subs!.entries).toHaveLength(2);
        expect(channelText(subs!, 0, ocrRegionStyleName(0))).toBe('of unprecedented force.');
        expect(channelText(subs!, 1, ocrRegionStyleName(0))).toBe('On the American side.');
    });

});

describe('OcrDialog regions', () => {
    const styleList = [SubtitleStyle.new('default')];
    const anchor = (x: number, y: number, width: number, height: number): OcrAnchor => ({
        x, y, width, height, hitCount: 4,
    });

    test('assigns sequential REGION style names without skipping', () => {
        const first = createRegion(DEFAULT_OCR_ROI, 0, [], styleList);
        expect(first.styleName).toBe('REGION_1');
        const second = createRegion(DEFAULT_OCR_ROI, 0, [first], styleList);
        expect(second.styleName).toBe('REGION_2');
        expect(nextRegionStyleName([first, second], styleList)).toBe('REGION_3');
    });

    test('auto-detected regions preserve mappings and fill the next region name', () => {
        const previous = [createRegion(DEFAULT_OCR_ROI, 0, [], styleList)];
        const next = replaceRegionsFromAnchors(
            previous,
            [anchor(0.1, 0.8, 0.8, 0.06), anchor(0.1, 0.87, 0.8, 0.05)],
            styleList,
        );
        expect(next.map((region) => region.styleName)).toEqual(['REGION_1', 'REGION_2']);
        const targets = regionAnchors(next);
        expect(targets).toHaveLength(2);
        expect(targets[1]).toMatchObject({ x: 0.1, y: 0.87, width: 0.8, height: 0.05, hitCount: 4 });
    });

    test('validates new style names', () => {
        const region = createRegion(DEFAULT_OCR_ROI, 0, [], styleList);
        expect(regionStyleError(region, ['default'])).toBeNull();
        region.styleName = '  ';
        expect(regionStyleError(region, ['default'])).toBe('empty');
        region.styleName = OCR_EXTRA_STYLE_NAME;
        expect(regionStyleError(region, ['default'])).toBe('reserved');
        region.styleName = 'default';
        expect(regionStyleError(region, ['default'])).toBe('duplicate');
        region.styleMode = 'use';
        expect(regionStyleError(region, ['default'])).toBeNull();
    });
});
