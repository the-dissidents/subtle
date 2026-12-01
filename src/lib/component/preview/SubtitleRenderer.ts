import type { CanvasManager } from "../../CanvasManager";
import { type Positioning, SubtitleEntry, type SubtitleStyle, Subtitles } from "../../core/Subtitles.svelte";
import { AlignMode } from "../../core/Labels";
import { EventHost } from "@the_dissidents/svelte-ui";
import { Typography } from "../../details/Typography";
import { layoutText, type EvaluatedStyle, type Line } from "../../details/TextLayout";

export type LineBox = {
    x: number, y: number,
    style: SubtitleStyle,
    entry: SubtitleEntry,
    // position of the reference point, i.e. used in ASS positioning
    refX: number, refY: number,
    scale: number,
    line: Line
};

type WrappedEntry = {
    oldIndex: number,
    newIndex: number,
    entry: SubtitleEntry
};

type Box = {
    x: number, y: number,
    w: number, h: number,
};

function getBoxFromLine(line: Line, x: number, y: number): Box {
    return {
        x: x ,
        y: y - line.height,
        w: line.width,
        h: line.height,
    };
}

function boxIntersects(a: LineBox, b: Box) {
    // more lenient on X-axis because we only shift boxes around on Y, and we want to deal with empty lines (zero-width boxes) correctly
    const h = a.x + a.line.width >= b.x && b.x + b.w >= a.x;
    const v = a.y + a.line.height > b.y && b.y + b.h > a.y;
    return h && v;
}

function isLeft(alignment: AlignMode) {
    return alignment == AlignMode.BottomLeft
        || alignment == AlignMode.CenterLeft
        || alignment == AlignMode.TopLeft;
}

function isCenterH(alignment: AlignMode) {
    return alignment == AlignMode.BottomCenter
        || alignment == AlignMode.Center
        || alignment == AlignMode.TopCenter;
}

function isRight(alignment: AlignMode) {
    return alignment == AlignMode.BottomRight
        || alignment == AlignMode.CenterRight
        || alignment == AlignMode.TopRight;
}

function isTop(alignment: AlignMode) {
    return alignment == AlignMode.TopLeft
        || alignment == AlignMode.TopCenter
        || alignment == AlignMode.TopRight;
}

function isCenterV(alignment: AlignMode) {
    return alignment == AlignMode.CenterLeft
        || alignment == AlignMode.Center
        || alignment == AlignMode.CenterRight;
}

function isBottom(alignment: AlignMode) {
    return alignment == AlignMode.BottomLeft
        || alignment == AlignMode.BottomCenter
        || alignment == AlignMode.BottomRight;
}

export class SubtitleRenderer {
    #subs: Subtitles;

    #currentEntries: WrappedEntry[] = [];
    #sortedEntries: WrappedEntry[] = [];
    #prefixMaxEnd: number[] = [];

    #currentTime = 0;
    #hMargin = 0;
    #vMargin = 0;
    #scale = 1;
    #dirty = true;

    #layout: LineBox[] = [];

    get layout() {
        return this.#layout;
    }

    get currentTime() {
        return this.#currentTime;
    }

    get scale() {
        return this.#scale;
    }

    readonly onLayoutChanged = new EventHost<[LineBox[]]>();

    constructor(
        private readonly manager: CanvasManager,
        subtitles: Subtitles)
    {
        this.#subs = subtitles;
        manager.onDisplaySizeChanged.bind(this, () => {
            this.updateResolution();
        });
        this.updateResolution();
        this.updateTimes();
    }

    invalidate() {
        this.#dirty = true;
    }

    changeSubtitles(newSubs: Subtitles) {
        this.#subs = newSubs;
        this.updateResolution();
        this.updateTimes();
        this.#dirty = true;
    }

    updateResolution() {
        const [width, height] = this.manager.physicalSize;
        const ratio = this.#subs.metadata.width / this.#subs.metadata.height;
        if (width / height < ratio) {
            [this.#hMargin, this.#vMargin] = [0, (height - width / ratio) / 2];
            this.#scale = width / this.#subs.metadata.width * this.#subs.metadata.scalingFactor;
        } else {
            [this.#hMargin, this.#vMargin] = [(width - height * ratio) / 2, 0];
            this.#scale = height / this.#subs.metadata.height * this.#subs.metadata.scalingFactor;
        }
        this.#dirty = true;
        // TODO: investigate https://github.com/libass/libass/blob/695509365f152bd28720a0c0e036d46836ee9345/libass/ass_render.c#L2161
    }

    updateTimes() {
        this.#sortedEntries = this.#subs.entries
            .map((x, i) => ({oldIndex: i, newIndex: -1, entry: x}))
            .toSorted((a, b) => a.entry.start - b.entry.start);
        this.#prefixMaxEnd = new Array<number>(this.#sortedEntries.length);
        let maxEnd = -Infinity;
        for (let i = 0; i < this.#sortedEntries.length; i++) {
            this.#sortedEntries[i].newIndex = i;
            maxEnd = Math.max(maxEnd, this.#sortedEntries[i].entry.end);
            this.#prefixMaxEnd[i] = maxEnd;
        }

        this.#searchCurrentEntries();
        this.#dirty = true;
    }

    #searchCurrentEntries(): boolean {
        const n = this.#sortedEntries.length;
        const next: WrappedEntry[] = [];
        if (n > 0) {
            let lo = 0, hi = n - 1, right = -1;
            while (lo <= hi) {
                const mid = (lo + hi) >>> 1;
                if (this.#sortedEntries[mid].entry.start <= this.#currentTime) {
                    right = mid;
                    lo = mid + 1;
                } else {
                    hi = mid - 1;
                }
            }
            for (let i = right; i >= 0; i--) {
                if (this.#prefixMaxEnd[i] <= this.#currentTime) break;
                const w = this.#sortedEntries[i];
                if (w.entry.end > this.#currentTime)
                    next.push(w);
            }
            next.sort((a, b) => a.oldIndex - b.oldIndex);
        }

        let changed = next.length !== this.#currentEntries.length;
        if (!changed) {
            for (let i = 0; i < next.length; i++) {
                if (next[i].entry !== this.#currentEntries[i].entry) {
                    changed = true;
                    break;
                }
            }
        }
        if (changed) {
            this.#currentEntries = next;
            this.#dirty = true;
        }
        return changed;
    }

    #basePoint(align: AlignMode, style: SubtitleStyle, pos: Positioning): [number, number, 1 | -1] {
        let x = 0, y = 0, dy: 1 | -1 = 1;
        if (pos !== null) {
            x = pos.x * this.#scale + this.#hMargin;
            y = pos.y * this.#scale + this.#vMargin;
            dy = isBottom(align) ? -1 : 1;
        } else {
            const [width, height] = this.manager.physicalSize;
            if (isLeft(align))
                x = style.margin.left * this.#scale + this.#hMargin;
            if (isCenterH(align))
                x = width / 2;
            if (isRight(align))
                x = width - (style.margin.right * this.#scale + this.#hMargin);

            if (isTop(align))
                y = style.margin.top * this.#scale + this.#vMargin;
            if (isCenterV(align))
                y = height / 2;
            if (isBottom(align)) {
                y = height - (style.margin.bottom * this.#scale + this.#vMargin);
                dy = -1;
            }
        }
        return [x, y, dy];
    }

    render(ctx: CanvasRenderingContext2D) {
        const [width, height] = this.manager.physicalSize;
        ctx.strokeStyle = 'white';
        ctx.lineWidth = 1;
        ctx.beginPath();
        ctx.rect(this.#hMargin, this.#vMargin,
            width - 2 * this.#hMargin, height - 2 * this.#vMargin);
        ctx.stroke();

        if (!this.#dirty) return;
        this.#dirty = false;

        const styleFonts = new Map<SubtitleStyle, EvaluatedStyle>(this.#subs.styles.map((style) => {
            const fontFamily = style.font ? `"${style.font}", sans-serif` : 'sans-serif';
            const factor = style.font ? Typography.getRealDimFactor(style.font) : 1;
            const cssSize = factor * style.size * this.#scale;
            return [style, {
                size: cssSize, fontFamily,
                color: style.color,
                bold: style.styles.bold,
                italic: style.styles.italic,
                underline: style.styles.underline,
                strikethrough: style.styles.strikethrough
            }];
        }));

        this.#layout = [];

        const reverseStyles = this.#subs.styles.toReversed().filter((x) => !x.hidden);
        for (const style of reverseStyles)
        for (const ent of this.#currentEntries) {
            const text = ent.entry.texts.get(style);
            if (!text) continue;

            const lineWidth = width - this.#hMargin * 2 -
                (style.margin.left + style.margin.right) * this.#scale;
            const lines = layoutText(text, ctx, {
                warpStyle: style.wrapStyle,
                baseStyle: styleFonts.get(style)!,
                lineWidth,
            });

            const alignment = ent.entry.alignment ?? style.alignment;
            const [bx, by, dy] = this.#basePoint(alignment, style, ent.entry.positioning);

            // start from the bottom if aligned at the bottom, or vice versa
            if (dy < 0) lines.reverse();

            for (const line of lines) {
                const [x, y] = [bx, by];
                const newBox = getBoxFromLine(line, x, y);
                newBox.x += isRight(alignment)   ? -newBox.w
                          : isCenterH(alignment) ? -newBox.w * 0.5 : 0;
                newBox.y += isTop(alignment)     ? newBox.h
                          : isCenterV(alignment) ? newBox.h * 0.5 : 0;

                while (true) {
                    const overlapping = this.#layout.find(
                        (box) => (!ent.entry.positioning || box.entry == ent.entry)
                            && boxIntersects(box, newBox));
                    if (!overlapping) break;
                    newBox.y = dy > 0
                        ? Math.max(newBox.y + 1, overlapping.y + overlapping.line.height)
                        : Math.min(newBox.y - 1, overlapping.y - newBox.h);
                }

                this.#layout.push({
                    ...newBox, entry: ent.entry,
                    scale: this.#scale, line, style,
                    refX: (bx - this.#hMargin) / this.#scale,
                    refY: (by - this.#vMargin) / this.#scale,
                });
            }
        }

        this.onLayoutChanged.dispatch(this.#layout);
    }

    setTime(time: number): boolean {
        if (time == this.currentTime) return false;
        this.#currentTime = time;
        return this.#searchCurrentEntries();
    }
}

