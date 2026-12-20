import { arch, platform } from "@tauri-apps/plugin-os";
import type { OcrRoi } from "$lib/bindings/OcrRoi";
import type { StreamDescription } from "$lib/bindings/StreamDescription";
import { SubtitleEntry, Subtitles } from "$lib/core/Subtitles.svelte";
import type { OcrCue } from "$lib/bindings/OcrCue";

/** OCR is compiled out on Intel Macs (the universal x86_64 slice). */
export function isOcrSupportedPlatform(
    osPlatform: string = platform(),
    osArch: string = arch()
): boolean {
    return !(osPlatform === 'macos' && osArch === 'x86_64');
}

/** Default normalized ROI locked to the standard bottom subtitle region. */
export const DEFAULT_OCR_ROI: Readonly<OcrRoi> = {
    x: 0.08,
    y: 0.78,
    width: 0.84,
    height: 0.18,
};

const BITMAP_SUBTITLE_CODECS = new Set([
    'dvd_subtitle',
    'dvdsub',
    's_vobsub',
    'hdmv_pgs_subtitle',
    'pgssub',
    'dvb_subtitle',
    'dvbsub',
    'xsub',
    'dvb_teletext',
]);

/** Returns true if an FFmpeg subtitle codec ID represents VobSub or bitmap graphics subtitles. */
export function isBitmapSubtitleCodec(codecId: string | null | undefined): boolean {
    if (!codecId) return false;
    return BITMAP_SUBTITLE_CODECS.has(codecId.trim().toLowerCase());
}

/** Filters media stream descriptions down to embedded bitmap/VobSub subtitle streams. */
export function getBitmapSubtitleStreams(streams: readonly StreamDescription[]): StreamDescription[] {
    return streams.filter((s) => s.type === 'subtitle' && isBitmapSubtitleCodec(s.codecId));
}

/** Clamps a normalized ROI rectangle into valid `[0..1]` bounds with minimum dimensions. */
export function clampOcrRoi(roi: OcrRoi, minW = 0.05, minH = 0.04): OcrRoi {
    const width = Math.min(1, Math.max(minW, Number.isFinite(roi.width) ? roi.width : DEFAULT_OCR_ROI.width));
    const height = Math.min(1, Math.max(minH, Number.isFinite(roi.height) ? roi.height : DEFAULT_OCR_ROI.height));
    const x = Math.min(1 - width, Math.max(0, Number.isFinite(roi.x) ? roi.x : DEFAULT_OCR_ROI.x));
    const y = Math.min(1 - height, Math.max(0, Number.isFinite(roi.y) ? roi.y : DEFAULT_OCR_ROI.y));
    return { x, y, width, height };
}

type MergedOcrCue = {
    start: number;
    end: number;
    text: string;
};

function normalizedOcrKey(text: string): string {
    let key = '';
    for (const ch of text) {
        if (/[\p{L}\p{N}]/u.test(ch)) key += ch.toLowerCase();
    }
    return key;
}

function codePointLength(text: string): number {
    return [...text].length;
}

function mergeAndFilterTrack(cues: readonly OcrCue[], minConfidence: number): MergedOcrCue[] {
    const sorted = [...cues].sort((a, b) => a.start - b.start);
    const out: MergedOcrCue[] = [];
    for (const raw of sorted) {
        const text = raw.text.trim();
        if (
            text.length === 0
            || !Number.isFinite(raw.start)
            || !Number.isFinite(raw.end)
            || !Number.isFinite(raw.confidence)
            || raw.confidence < minConfidence
        ) continue;

        let start = Math.max(0, raw.start);
        const end = Math.max(raw.end, start);
        if (end <= start) continue;

        const prev = out.at(-1);
        if (prev && start <= prev.end + 0.5 && normalizedOcrKey(prev.text) === normalizedOcrKey(text)) {
            prev.end = Math.max(prev.end, end);
            if (codePointLength(text) > codePointLength(prev.text)) prev.text = text;
            continue;
        }
        if (prev && start < prev.end) start = prev.end;
        if (end > start) out.push({ start, end, text });
    }
    return out;
}

function combineTracks(cues: readonly OcrCue[], minConfidence: number): MergedOcrCue[] {
    const trackIds = [...new Set(cues.map((cue) => cue.track))].sort((a, b) => a - b);
    const perTrack = trackIds.map((track) =>
        mergeAndFilterTrack(cues.filter((cue) => cue.track === track), minConfidence));
    if (perTrack.length === 0) return [];
    if (perTrack.length === 1) return perTrack[0];

    const topTrack = perTrack[0];
    const botTrack = perTrack[1];
    const usedBot = new Array<boolean>(botTrack.length).fill(false);
    const combined: MergedOcrCue[] = [];

    for (const top of topTrack) {
        const topDur = Math.max(top.end - top.start, 0.04);
        let matchedBot = -1;
        for (let i = 0; i < botTrack.length; i++) {
            if (usedBot[i]) continue;
            const bot = botTrack[i]!;
            const overlap = Math.max(0, Math.min(top.end, bot.end) - Math.max(top.start, bot.start));
            const botDur = Math.max(bot.end - bot.start, 0.04);
            const minDur = Math.min(topDur, botDur);
            const maxDur = Math.max(topDur, botDur);
            const tolerance = Math.max(0.65, maxDur * 0.30);
            if (
                overlap >= minDur * 0.55
                && Math.abs(top.start - bot.start) <= tolerance
                && Math.abs(top.end - bot.end) <= tolerance
            ) {
                matchedBot = i;
                break;
            }
        }
        if (matchedBot >= 0) {
            usedBot[matchedBot] = true;
            const bot = botTrack[matchedBot]!;
            combined.push({
                start: Math.min(top.start, bot.start),
                end: Math.max(top.end, bot.end),
                text: top.text === bot.text ? top.text : `${top.text}\n${bot.text}`,
            });
        } else {
            combined.push(top);
        }
    }
    for (let i = 0; i < botTrack.length; i++) {
        if (!usedBot[i]) combined.push(botTrack[i]!);
    }
    for (let t = 2; t < perTrack.length; t++) combined.push(...perTrack[t]);

    combined.sort((a, b) => a.start - b.start);
    const clean: MergedOcrCue[] = [];
    for (const item of combined) {
        let start = item.start;
        const prev = clean.at(-1);
        if (prev && start < prev.end) {
            const mid = 0.5 * (prev.end + start);
            if (mid > prev.start + 0.04 && item.end > mid + 0.04) {
                prev.end = mid;
                start = mid;
            } else {
                start = prev.end;
            }
        }
        if (item.end > start + 0.03) clean.push({ start, end: item.end, text: item.text });
    }
    return clean;
}

/** Converts raw OCR cues into `subtle`'s editable `Subtitles` model. */
export function ocrCuesToSubtitles(cues: readonly OcrCue[], minConfidence: number): Subtitles | null {
    const merged = combineTracks(cues, minConfidence);
    if (merged.length === 0) return null;
    const subs = new Subtitles();
    const style = subs.styles[0];
    for (const cue of merged) {
        const entry = new SubtitleEntry(cue.start, cue.end);
        entry.texts.set(style, cue.text);
        subs.entries.push(entry);
    }
    subs.migrated = 'text';
    return subs;
}
