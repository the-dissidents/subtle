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
import type { OcrCue } from '../lib/bindings/OcrCue';
import {
    clampOcrRoi,
    DEFAULT_OCR_ROI,
    getBitmapSubtitleStreams,
    isBitmapSubtitleCodec,
    isOcrSupportedPlatform,
    ocrCuesToSubtitles,
} from '../lib/core/OcrUtils';
import { RichText } from '../lib/core/RichText';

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

    function cue(
        start: number,
        end: number,
        text: string,
        confidence = 0.99,
        track = 0,
    ): OcrCue {
        return { start, end, track, text, confidence };
    }

    test('converts raw OCR cues into editable Subtitles entries with exact timestamps', () => {
        const subs = ocrCuesToSubtitles([
            cue(1.24, 3.68, '今晚月色真美。'),
            cue(65.05, 68.9, 'First line of VobSub\nSecond line of VobSub'),
        ], 0.9);
        expect(subs).not.toBeNull();
        expect(subs!.migrated).toBe('text');
        expect(subs!.entries).toHaveLength(2);
        const style = subs!.styles[0];
        expect(subs!.entries[0].start).toBeCloseTo(1.24, 3);
        expect(subs!.entries[0].end).toBeCloseTo(3.68, 3);
        expect(RichText.toString(subs!.entries[0].texts.get(style)!)).toBe('今晚月色真美。');
        expect(subs!.entries[1].start).toBeCloseTo(65.05, 3);
        expect(subs!.entries[1].end).toBeCloseTo(68.9, 3);
        expect(RichText.toString(subs!.entries[1].texts.get(style)!)).toBe(
            'First line of VobSub\nSecond line of VobSub'
        );
        expect(ocrCuesToSubtitles([], 0.9)).toBeNull();
    });

    test('merges adjacent equivalent OCR cues and drops empty or low-confidence cues', () => {
        const subs = ocrCuesToSubtitles([
            cue(1.0, 1.2, ' hello ', 0.9),
            cue(1.2, 2.0, 'hello', 0.8),
            cue(2.1, 2.5, '   ', 0.9),
            cue(3.0, 4.0, 'world', 0.9),
            cue(5.0, 6.0, 'low', 0.59),
            cue(6.0, 7.0, 'nan', Number.NaN),
        ], 0.6);
        expect(subs).not.toBeNull();
        expect(subs!.entries).toHaveLength(2);
        expect(subs!.entries[0].start).toBeCloseTo(1.0, 3);
        expect(subs!.entries[0].end).toBeCloseTo(2.0, 3);
        expect(RichText.toString(subs!.entries[0].texts.get(subs!.styles[0])!)).toBe('hello');
    });

    test('prefers the fuller variant when merging spacing and punctuation variants', () => {
        const subs = ocrCuesToSubtitles([
            cue(1.0, 2.0, 'ofunprecedented force.', 0.99),
            cue(2.0, 3.0, 'of unprecedented force.', 0.97),
            cue(3.0, 4.0, 'On the American side', 0.99),
            cue(4.0, 5.0, 'On the American side.', 0.98),
        ], 0.5);
        expect(subs!.entries).toHaveLength(2);
        expect(RichText.toString(subs!.entries[0].texts.get(subs!.styles[0])!)).toBe(
            'of unprecedented force.'
        );
        expect(RichText.toString(subs!.entries[1].texts.get(subs!.styles[0])!)).toBe(
            'On the American side.'
        );
        expect(subs!.entries[0].end).toBeCloseTo(3.0, 3);
    });

    test('combines wrapped top and bottom OCR tracks with offset timings', () => {
        const subs = ocrCuesToSubtitles([
            cue(10.0, 20.0, 'top line', 0.99, 0),
            cue(8.7, 19.9, 'bottom line', 0.98, 1),
        ], 0.9);
        expect(subs!.entries).toHaveLength(1);
        expect(subs!.entries[0].start).toBeCloseTo(8.7, 3);
        expect(subs!.entries[0].end).toBeCloseTo(20.0, 3);
        expect(RichText.toString(subs!.entries[0].texts.get(subs!.styles[0])!)).toBe(
            'top line\nbottom line'
        );
    });
});
