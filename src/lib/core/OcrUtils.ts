import { arch, platform } from "@tauri-apps/plugin-os";
import type { OcrRoi } from "$lib/bindings/OcrRoi";
import type { StreamDescription } from "$lib/bindings/StreamDescription";
import { SubtitleEntry, SubtitleStyle, Subtitles } from "$lib/core/Subtitles.svelte";
import type { OcrCue } from "$lib/bindings/OcrCue";
import type { OcrRect } from "$lib/bindings/OcrRect";
import type { OcrAnchor } from "$lib/bindings/OcrAnchor";
import { clusterOcrLines, type OcrClusterLine } from "./OcrClustering";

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

export const OCR_EXTRA_STYLE_NAME = 'EXTRA';

export function ocrRegionStyleName(track: number): string {
    return `REGION_${track + 1}`;
}

type TrackedRect = OcrRect & { track: number };
type CueDraft = {
    start: number;
    end: number;
    rects: TrackedRect[];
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

function isValidRect(rect: OcrRect, minConfidence: number): boolean {
    const text = rect.text.trim();
    return text.length > 0
        && Number.isFinite(rect.x)
        && Number.isFinite(rect.y)
        && Number.isFinite(rect.width)
        && Number.isFinite(rect.height)
        && rect.width > 0
        && rect.height > 0
        && Number.isFinite(rect.confidence)
        && rect.confidence >= minConfidence;
}

function joinTexts(texts: readonly string[]): string {
    return texts
        .map((text) => text.trim())
        .filter((text) => text.length > 0)
        .join('\n');
}

function rectsText(rects: readonly OcrRect[]): string {
    return joinTexts(rects.map((rect) => rect.text));
}

function mergeAndFilterTrack(
    cues: readonly OcrCue[],
    track: number,
    minConfidence: number,
): CueDraft[] {
    const drafts: CueDraft[] = [];
    for (const raw of cues) {
        if (raw.track !== track || !Number.isFinite(raw.start) || !Number.isFinite(raw.end)) continue;
        const rects = raw.rects
            .filter((rect) => isValidRect(rect, minConfidence))
            .map((rect) => ({ ...rect, text: rect.text.trim(), track }));
        if (rects.length === 0) continue;
        const start = Math.max(0, raw.start);
        const end = Math.max(raw.end, start);
        if (end <= start) continue;
        drafts.push({ start, end, rects });
    }
    drafts.sort((a, b) => a.start - b.start);
    const out: CueDraft[] = [];
    for (const draft of drafts) {
        const text = rectsText(draft.rects);
        const prev = out.at(-1);
        if (prev && draft.start <= prev.end + 0.5
            && normalizedOcrKey(rectsText(prev.rects)) === normalizedOcrKey(text)) {
            prev.end = Math.max(prev.end, draft.end);
            if (codePointLength(text) > codePointLength(rectsText(prev.rects))) prev.rects = draft.rects;
            continue;
        }
        if (prev && draft.start < prev.end) draft.start = prev.end;
        if (draft.end > draft.start) out.push({ ...draft, rects: [...draft.rects] });
    }
    return out;
}

function combineTracks(cues: readonly OcrCue[], minConfidence: number): CueDraft[] {
    const trackIds = [...new Set(cues.map((cue) => cue.track))].sort((a, b) => a - b);
    const perTrack = trackIds.map((track) => mergeAndFilterTrack(cues, track, minConfidence));
    if (perTrack.length === 0) return [];
    if (perTrack.length === 1) return perTrack[0];

    const topTrack = perTrack[0];
    const botTrack = perTrack[1];
    const usedBot = new Array<boolean>(botTrack.length).fill(false);
    const combined: CueDraft[] = [];

    for (const top of topTrack) {
        const topDur = Math.max(top.end - top.start, 0.04);
        let matchedBot = -1;
        for (let i = 0; i < botTrack.length; i++) {
            if (usedBot[i]) continue;
            const bot = botTrack[i];
            const overlap = Math.max(0, Math.min(top.end, bot.end) - Math.max(top.start, bot.start));
            const botDur = Math.max(bot.end - bot.start, 0.04);
            const minDur = Math.min(topDur, botDur);
            const maxDur = Math.max(topDur, botDur);
            const tolerance = Math.max(0.65, maxDur * 0.40);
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
            const bot = botTrack[matchedBot];
            combined.push({
                start: Math.min(top.start, bot.start),
                end: Math.max(top.end, bot.end),
                rects: [...top.rects, ...bot.rects],
            });
        } else {
            combined.push(top);
        }
    }
    for (let i = 0; i < botTrack.length; i++) {
        if (!usedBot[i]) combined.push(botTrack[i]);
    }
    for (let t = 2; t < perTrack.length; t++) combined.push(...perTrack[t]);

    combined.sort((a, b) => a.start - b.start);
    const clean: CueDraft[] = [];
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
        if (item.end > start + 0.03) clean.push({ start, end: item.end, rects: item.rects });
    }
    return clean;
}

function anchorIndexForRect(rect: OcrRect, anchors: readonly OcrAnchor[]): number {
    const cx = rect.x + rect.width * 0.5;
    const cy = rect.y + rect.height * 0.5;
    return anchors.findIndex((anchor) =>
        cx >= anchor.x
        && cx <= anchor.x + anchor.width
        && cy >= anchor.y
        && cy <= anchor.y + anchor.height);
}

export type OcrRegionStyleAssignment =
    | { type: 'use'; style: SubtitleStyle }
    | { type: 'new'; name: string };

function resolveRegionStyleAssignments(
    anchors: readonly OcrAnchor[],
    assignments: readonly OcrRegionStyleAssignment[],
): { styles: (SubtitleStyle | undefined)[]; keys: number[] } | null {
    if (assignments.length !== anchors.length) return null;
    const newStyles = new Map<string, SubtitleStyle>();
    const styleIds = new Map<SubtitleStyle, number>();
    let nextStyleId = 1;
    const styles = anchors.map((_, index) => {
        const assignment = assignments[index]!;
        if (assignment.type === 'use') return assignment.style;
        const name = assignment.name.trim();
        if (!name) return undefined;
        let style = newStyles.get(name);
        if (!style) {
            style = SubtitleStyle.new(name);
            newStyles.set(name, style);
        }
        return style;
    });
    const keys = styles.map((style) => {
        if (!style) return -1;
        let id = styleIds.get(style);
        if (id === undefined) {
            id = nextStyleId++;
            styleIds.set(style, id);
        }
        return id;
    });
    return { styles, keys };
}

/**
 * Converts raw tracked OCR cues into `subtle`'s editable `Subtitles` model.
 * Lines are clustered by visual impression (color/size) and placement; main clusters map to
 * user-assigned region styles (or `REGION_n` styles in legacy mode), while background /
 * out-of-anchor lines share a single `EXTRA` style.
 */
export function ocrCuesToSubtitles(
    cues: readonly OcrCue[],
    minConfidence: number,
    anchors: readonly OcrAnchor[] = [],
    regionAssignments?: readonly OcrRegionStyleAssignment[],
): Subtitles | null {
    const merged = combineTracks(cues, minConfidence);
    if (merged.length === 0) return null;

    const useAnchors = anchors.length > 0;
    const clusterLines: OcrClusterLine[] = [];
    for (let cueIndex = 0; cueIndex < merged.length; cueIndex++) {
        const cue = merged[cueIndex]!;
        for (const rect of cue.rects) {
            const anchorIndex = useAnchors ? anchorIndexForRect(rect, anchors) : rect.track;
            clusterLines.push({
                cueIndex,
                rect,
                regionIndex: anchorIndex,
                insideAnchor: anchorIndex >= 0,
            });
        }
    }
    const resolved = regionAssignments
        ? resolveRegionStyleAssignments(anchors, regionAssignments)
        : null;
    const assignment = clusterOcrLines(clusterLines, resolved?.keys);
    const legacyStyles = resolved
        ? []
        : Array.from({ length: assignment.mainClusterCount }, (_, index) =>
            SubtitleStyle.new(ocrRegionStyleName(index)));

    const cueTexts = merged.map(() => new Map<SubtitleStyle, string[]>());
    const usedStyles = new Set<SubtitleStyle>();
    let extraStyle: SubtitleStyle | null = null;
    const getExtraStyle = () => {
        if (!extraStyle) extraStyle = SubtitleStyle.new(OCR_EXTRA_STYLE_NAME);
        return extraStyle;
    };

    for (let lineIndex = 0; lineIndex < clusterLines.length; lineIndex++) {
        const line = clusterLines[lineIndex]!;
        const styleIndex = assignment.lineStyles[lineIndex]!;
        let style: SubtitleStyle | undefined;
        if (styleIndex < 0) style = getExtraStyle();
        else if (resolved) style = resolved.styles[line.regionIndex];
        else style = legacyStyles[styleIndex];
        if (!style) style = getExtraStyle();
        let texts = cueTexts[line.cueIndex]!.get(style);
        if (!texts) {
            texts = [];
            cueTexts[line.cueIndex]!.set(style, texts);
        }
        texts.push(line.rect.text);
        usedStyles.add(style);
    }

    const styleOrder: SubtitleStyle[] = [];
    const addStyle = (style: SubtitleStyle | undefined) => {
        if (style && usedStyles.has(style) && !styleOrder.includes(style)) styleOrder.push(style);
    };
    if (resolved) {
        for (const style of resolved.styles) addStyle(style);
    } else {
        for (const style of legacyStyles) addStyle(style);
    }
    addStyle(extraStyle ?? undefined);
    for (const style of usedStyles) addStyle(style);

    const subs = new Subtitles();
    subs.styles = styleOrder;
    for (let cueIndex = 0; cueIndex < merged.length; cueIndex++) {
        const bucket = cueTexts[cueIndex]!;
        if (bucket.size === 0) continue;
        const cue = merged[cueIndex]!;
        const entry = new SubtitleEntry(cue.start, cue.end);
        for (const style of styleOrder) {
            const texts = bucket.get(style);
            if (!texts) continue;
            const text = joinTexts(texts);
            if (text) entry.texts.set(style, text);
        }
        if (entry.texts.size > 0) subs.entries.push(entry);
    }
    if (subs.entries.length === 0) return null;
    subs.migrated = 'text';
    return subs;
}
