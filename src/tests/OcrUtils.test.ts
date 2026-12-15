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
import {
    clampOcrRoi,
    DEFAULT_OCR_ROI,
    getBitmapSubtitleStreams,
    isBitmapSubtitleCodec,
    isOcrSupportedPlatform,
    parseOcrSrtToSubtitles,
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

    test('parses UTF-8 SRT output from OCR into editable Subtitles entries with exact timestamps', () => {
        const srt = [
            '1',
            '00:00:01,240 --> 00:00:03,680',
            '今晚月色真美。',
            '',
            '2',
            '00:01:05,050 --> 00:01:08,900',
            'First line of VobSub',
            'Second line of VobSub',
            '',
        ].join('\n');

        const subs = parseOcrSrtToSubtitles(srt);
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

        expect(parseOcrSrtToSubtitles('   \n  ')).toBeNull();
    });
});
