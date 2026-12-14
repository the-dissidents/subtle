import * as Color from "colorjs.io/fn";
import { Basic } from "../../Basic";
import { Debug } from "@the_dissidents/tauri-debug";
import { DeserializationError } from "../Serialization";
import { SubtitleEntry, Subtitles, SubtitleStyle } from "../Subtitles.svelte";
import { type SubtitleFormat, type SubtitleParser, type SubtitleWriter } from "./Format";
import { AlignMode } from "../Labels";
import { SubtitleTools } from "../SubtitleUtil.svelte";
import { ASSString, type ASSStringWarnings } from "./ASSString";
import { WrapStyle } from "../../details/TextLayout";

export const ASSSubtitles = {
    detect(source) {
        if (typeof source !== 'string') return false;
        try {
            new ASSParser(source);
            return true;
        } catch {
            return false;
        }
    },
    parse: (source) => new ASSParser(source as string),
    write: (subs) => new ASSWriter(subs)
} satisfies SubtitleFormat;

export type ASSParseInvalidMessage = {
    type: 'invalid-style-field',
    name: string,
    field: string,
    value: string
} | {
    type: 'duplicate-style-definition',
    name: string
} | {
    type: 'no-styles',
} | {
    type: 'undefined-style',
    name: string
} | {
    type: 'invalid-event-field',
    line: number,
    field: string,
    value: string
};

export type ASSParseUnsupportedMessage = {
    type: 'ignored-style-field',
    name: string,
    field: string,
    value: string
} | {
    type: 'unsupported-override-tag',
    name: string,
    occurrence: number,
} | {
    type: 'ignored-drawing-command',
    occurrence: number,
} | {
    type: 'ignored-special-character',
    name: string,
    occurrence: number
} | {
    type: 'ignored-event-field',
    field: string,
    occurrence: number
} | {
    type: 'ignored-embedded-fonts'
};

export type ASSParseMessage =
    ({ category: 'invalid' } & ASSParseInvalidMessage)
  | ({ category: 'unsupported' } & ASSParseUnsupportedMessage);

export class ASSParser implements SubtitleParser {
    #subs: Subtitles;
    #sections: Map<string, string>;
    #warnings: ASSParseMessage[] = [];
    #parsed = false;
    #defaultWrapStyle = WrapStyle.Balanced;

    constructor(source: string) {
        this.#sections = parseASSSections(source);
        if (this.#sections.size == 0)
            throw new DeserializationError('invalid ASS');
        this.#subs = new Subtitles();
        this.#parseScriptInfo();
    }

    decode() {
        if (this.#parsed) {
            this.#warnings = [];
            this.#subs = new Subtitles();
            this.#defaultWrapStyle = WrapStyle.Balanced;
            this.#parseScriptInfo();
        }
        this.#parseStyles();
        this.#parseEvents();
        this.#parseFonts();
        this.#subs.migrated = 'ASS';
        this.#parsed = true;
        return { messages: this.#warnings, subs: this.#subs };
    }

    get messages(): readonly ASSParseMessage[] {
        Debug.assert(this.#parsed);
        return this.#warnings;
    }

    #invalid(w: ASSParseInvalidMessage) {
        this.#warnings.push({...w, category: 'invalid'});
    }

    #unsupported(w: ASSParseUnsupportedMessage) {
        this.#warnings.push({...w, category: 'unsupported'});
    }

    #parseScriptInfo() {
        const text = this.#sections.get('Script Info');
        if (text === undefined)
            throw new DeserializationError('invalid ASS: script info not found');

        const entryRegex = /^([^;\r\n][^:\r\n]*?): *(.*)$/gm;
        const infos = new Map([...text.matchAll(entryRegex)]
            .map((x) => [x[1].trim(), x[2].trim()]));
        this.#subs.metadata.title = infos.get('Title') ?? this.#subs.metadata.title;
        if (infos.has('PlayResX')) {
            const n = Number.parseInt(infos.get('PlayResX')!);
            if (!Number.isNaN(n)) this.#subs.metadata.width = n;
        }
        if (infos.has('PlayResY')) {
            const n = Number.parseInt(infos.get('PlayResY')!);
            if (!Number.isNaN(n)) this.#subs.metadata.height = n;
        }
        const ycbcrMatrix = infos.get('YCbCr Matrix');
        if (ycbcrMatrix) {
            this.#subs.metadata.ycbcrMatrix = ycbcrMatrix;
        }
        const wrapStyle = infos.get('WrapStyle');
        switch (wrapStyle) {
            case '0': this.#defaultWrapStyle = WrapStyle.Balanced; break;
            case '1': this.#defaultWrapStyle = WrapStyle.Greedy; break;
            case '2': this.#defaultWrapStyle = WrapStyle.NoWrap; break;
        }
    }

    #parseAlignment(value: number): AlignMode | null {
        if (this.#sections.has('V4 Styles')) switch (value) {
            // Reference: https://aegisub.org/docs/latest/ass_tags/
            // section "Line alignment (legacy)"
            case 1: return AlignMode.BottomLeft;
            case 2: return AlignMode.BottomCenter;
            case 3: return AlignMode.BottomRight;
            case 5: return AlignMode.TopLeft;
            case 6: return AlignMode.TopCenter;
            case 7: return AlignMode.TopRight;
            case 9: return AlignMode.CenterLeft;
            case 10: return AlignMode.Center;
            case 11: return AlignMode.CenterRight;
            default: return null;
        }
        if (value >= 1 && value <= 9) return value;
        return null;
    }

    #parseStyles() {
        const text = this.#sections.get('V4 Styles')
                ?? this.#sections.get('V4+ Styles')
                ?? this.#sections.get('V4++ Styles');
        if (text === undefined) {
            this.#invalid({ type: 'no-styles' });
            return;
        }
        const styleFieldMap = this.#sections.has('V4++ Styles')
            ? getASSFormatFieldMap('Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginT, MarginB, Encoding, RelativeTo')
            : getASSFormatFieldMap(text);
        if (styleFieldMap == null)
            throw new DeserializationError('invalid ASS');
        if (!styleFieldMap.has('Name'))
            throw new DeserializationError('invalid ASS');

        this.#subs.styles = [];

        const stylesRegex = /^Style:\s*(.*)$/gm;
        let first: SubtitleStyle | undefined;
        const nameToStyle = new Map<string, SubtitleStyle>();

        const styleMatches = text.matchAll(stylesRegex);
        for (const match of styleMatches) {
            const bool = (field: string, f: (x: boolean) => boolean | void) => {
                if (!styleFieldMap.has(field)) return;
                const value = items[styleFieldMap.get(field)!].trim();
                if (value == '-1' && f(true) !== false) return;
                else if (value == '0' && f(false) !== false) return;
                else this.#invalid({ type: 'invalid-style-field', name, field, value });
            };
            const float =
            (field: string, f: (x: number) => boolean | void) => {
                if (!styleFieldMap.has(field)) return;
                const value = items[styleFieldMap.get(field)!].trim();
                const n = Number.parseFloat(value);
                if (!isNaN(n) && f(n) !== false) return;
                this.#invalid({ type: 'invalid-style-field', name, field, value });
            };
            const color = (fields: string | string[], f: (x: Color.PlainColorObject) => boolean | void) => {
                const field = (Array.isArray(fields) ? fields : [fields]).find((k) => styleFieldMap.has(k));
                if (!field) return;
                const value = items[styleFieldMap.get(field)!].trim();
                const parsed = fromASSColor(value);
                if (parsed !== null && f(parsed) !== false) return;
                else this.#invalid({ type: 'invalid-style-field', name, field, value });
            };
            const ignore = (field: string, def: string | RegExp) => {
                if (!styleFieldMap.has(field)) return;
                const value = items[styleFieldMap.get(field)!].trim();
                if (typeof def == 'string'
                    ? value == def
                    : def.test(value)) return;
                this.#unsupported({ type: 'ignored-style-field', name, field, value });
            };

            const items = match[1].split(',');
            if (items.length != styleFieldMap.size)
                throw new DeserializationError('invalid ASS');
            const name = items[styleFieldMap.get('Name')!].trim();
            let style = nameToStyle.get(name);
            if (style === undefined) {
                const newStyle = $state(SubtitleStyle.new(name));
                newStyle.wrapStyle = this.#defaultWrapStyle;
                style = newStyle;
                this.#subs.styles.push(newStyle);
                nameToStyle.set(name, newStyle);
                if (!first) first = style;
            } else {
                this.#invalid({ type: 'duplicate-style-definition', name });
            }

            if (styleFieldMap.has('Fontname'))
                style.font = items[styleFieldMap.get('Fontname')!].trim();

            bool('Bold',        (x) => {style.styles.bold = x});
            bool('Italic',      (x) => {style.styles.italic = x});
            bool('Underline',   (x) => {style.styles.underline = x});
            bool('StrikeOut',   (x) => {style.styles.strikethrough = x});

            float('Fontsize',   (x) => {style.size = x});
            float('Outline',    (x) => {style.outline = x});
            float('Shadow',     (x) => {style.shadow = x});
            float('MarginL',    (x) => {style.margin.left = x});
            float('MarginR',    (x) => {style.margin.right = x});
            float('MarginT',    (x) => {style.margin.top = x});
            float('MarginB',    (x) => {style.margin.bottom = x});
            float('MarginV',    (x) => {[style.margin.top, style.margin.bottom] = [x, x]});
            float('Alignment',  (x) => {
                const a = this.#parseAlignment(x);
                if (a === null) return false;
                style.alignment = a;
            });

            color(['PrimaryColour', 'PrimaryColor'], (x) => {style.color = x});
            color(['OutlineColour', 'OutlineColor'], (x) => {style.outlineColor = x});
            color(['BackColour', 'BackColor'],       (x) => {style.shadowColor = x});

            ignore('ScaleX', /^100(\.0+)?$/);
            ignore('ScaleY', /^100(\.0+)?$/);
            ignore('Spacing', /^0(\.0+)?$/);
            ignore('Angle', /^0(\.0+)?$/);
            ignore('BorderStyle', '1');
            ignore('RelativeTo', '0');

            // FIXME: SecondaryColour is ignored and not warned here
            // because we don't know when to warn, yet we don't want to warn every time
        }

        if (!first) this.#invalid({ type: 'no-styles' });
    }

    #parseEvents() {
        const text = this.#sections.get('Events');
        if (text == null)
            throw new DeserializationError('invalid ASS');

        const fieldMap = getASSFormatFieldMap(text);
        if (fieldMap == null
         || !fieldMap.has('Start')
         || !fieldMap.has('End')
         || !fieldMap.has('Style')
         || !fieldMap.has('Text'))
            throw new DeserializationError('invalid ASS');

        const nameToStyle = new Map(this.#subs.styles.map((x) => [x.name, x]));
        const getStyleOrCreate = (styleName: string) => {
            let style = nameToStyle.get(styleName);
            if (!style) {
                this.#invalid({ type: 'undefined-style', name: styleName });
                const newStyle = $state(SubtitleStyle.new(styleName));
                newStyle.wrapStyle = this.#defaultWrapStyle;
                style = newStyle;
                nameToStyle.set(styleName, newStyle);
                this.#subs.styles.push(newStyle);
            }
            return style;
        };

        const ignoredField = new Map<string, number>();
        const warnings: ASSStringWarnings = {
            ignoredTags: new Map<string, number>(),
            ignoredDrawing: 0,
            ignoredSpecialCharacter: new Map<string, number>(),
        };

        const styleLayerCounts = new Map<SubtitleStyle, Map<number, number>>();
        const regex = RegExp(
            String.raw`^Dialogue:\s*((?:(?:[^,\n\r])*,){${fieldMap.size-1}})(.+)`, 'gm');
        let i = 0;
        for (const line of text.matchAll(regex)) {
            const timestamp = (field: string) => {
                const value = opts[fieldMap.get(field)!].trim();
                const t = Basic.parseTimestamp(value);
                if (t !== null) return t;
                this.#invalid({ type: 'invalid-event-field', line: i, field, value});
                return null;
            };
            const ignore = (field: string, def: string) => {
                if (!fieldMap.has(field) || opts[fieldMap.get(field)!].trim() === def) return;
                ignoredField.set(field, (ignoredField.get(field) ?? 0) + 1);
            };

            i++;
            const opts = line[1].split(',');
            const text = line[2];
            const start = timestamp('Start'),
                  end   = timestamp('End');
            if (start === null || end === null) continue;
            ignore('Effect', '');
            ignore('Name', '');
            ignore('MarginL', '0');
            ignore('MarginR', '0');
            ignore('MarginV', '0');
            ignore('MarginT', '0');
            ignore('MarginB', '0');
            ignore('Marked', '0');

            let layer = 0;
            if (fieldMap.has('Layer')) {
                const rawLayer = opts[fieldMap.get('Layer')!].trim();
                if (rawLayer.length > 0) {
                    const parsedLayer = Number.parseInt(rawLayer, 10);
                    if (!Number.isNaN(parsedLayer) && parsedLayer >= 0 && String(parsedLayer) === rawLayer) {
                        layer = parsedLayer;
                    } else {
                        this.#invalid({ type: 'invalid-event-field', line: i, field: 'Layer', value: rawLayer });
                    }
                }
            }

            const entry = new SubtitleEntry(start, end);
            const style = getStyleOrCreate(opts[fieldMap.get('Style')!].trim());
            entry.layers.set(style, layer);
            let counts = styleLayerCounts.get(style);
            if (!counts) {
                counts = new Map<number, number>();
                styleLayerCounts.set(style, counts);
            }
            counts.set(layer, (counts.get(layer) ?? 0) + 1);
            const { result, pos, alignment } = ASSString.parse(text, style, warnings);
            entry.texts.set(style, result);
            entry.positioning = pos;
            entry.alignment = alignment;

            this.#subs.entries.push(entry);
        }

        for (const [style, counts] of styleLayerCounts) {
            let bestLayer = 0;
            let bestCount = -1;
            for (const [layer, count] of counts) {
                if (count > bestCount || (count === bestCount && layer < bestLayer)) {
                    bestLayer = layer;
                    bestCount = count;
                }
            }
            style.defaultLayer = bestLayer;
        }

        if (warnings.ignoredDrawing > 0) this.#unsupported({
            type: 'ignored-drawing-command',
            occurrence: warnings.ignoredDrawing
        });
        warnings.ignoredTags.forEach((occurrence, name) => this.#unsupported({
            type: 'unsupported-override-tag',
            name, occurrence
        }));
        warnings.ignoredSpecialCharacter.forEach((occurrence, name) => this.#unsupported({
            type: 'ignored-special-character',
            name, occurrence
        }));
    }

    #parseFonts() {
        if (this.#sections.has('Fonts'))
            this.#unsupported({ type: 'ignored-embedded-fonts' });
    }
}

export type ASSAttachment = {
    name: string,
    content: string
};

export class ASSWriter implements SubtitleWriter {
    #styleNames = new Map<SubtitleStyle, string>();
    #fonts: ASSAttachment[] = [];
    #defaultWrapStyle = WrapStyle.Balanced;
    /** If set, only these styles are exported. */
    #useStyles: ReadonlySet<SubtitleStyle> | undefined;

    constructor(private subs: Subtitles) {
        this.#buildStyleNames();
    }

    #buildStyleNames() {
        this.#styleNames.clear();
        const mangle = (style: SubtitleStyle) =>
            SubtitleTools.getUniqueStyleName(
                this.subs, `${style.name.replace(',', '_')}_${this.#styleNames.size}`);

        for (const style of this.#exportedStyles()) {
            // `Default` seems to be a case-insensitive reserved word in the SSA format that always
            // points to the built-in default style; also, the fields of dialogue lines are not
            // permitted to contain commas. As a consequence, if we have a style name in conflict
            // with this we must mangle it.
            if (style.name.toLowerCase() == 'default' || style.name.includes(','))
                this.#styleNames.set(style, mangle(style));
            else
                this.#styleNames.set(style, style.name);
        }
    }

    /** Only export these styles (in both the style section and the dialogue lines). */
    useStyles(styles: Iterable<SubtitleStyle> | undefined) {
        this.#useStyles = styles === undefined ? undefined : new Set(styles);
        this.#buildStyleNames();
        return this;
    }

    #isStyleExported(style: SubtitleStyle) {
        return this.#useStyles === undefined || this.#useStyles.has(style);
    }

    /** The exported styles, in declaration order. */
    #exportedStyles() {
        return this.#useStyles === undefined
            ? this.subs.styles
            : this.subs.styles.filter((x) => this.#useStyles!.has(x));
    }

    // TODO: option: emitASS2

    #headerless = false;
    headerless(x = true) {
        this.#headerless = x;
        return this;
    }

    #useEntries?: SubtitleEntry[];
    useEntries(x: SubtitleEntry[] | undefined) {
        this.#useEntries = x;
        return this;
    }

    embeddFontData(name: string, ext: string, content: string) {
        this.#fonts.push({
            name: `${this.#fonts.length}_${name.replace(/\n|\s|,|./, '_')}.${ext}`,
            content
        });
    }

    #computeDefaultWrapStyle(subs: Subtitles): WrapStyle {
        const wrapStatistics: Record<WrapStyle, number> = {
            [WrapStyle.Balanced]: 0,
            [WrapStyle.Greedy]: 0,
            [WrapStyle.NoWrap]: 0,
        };

        subs.entries.forEach(
            (e) => e.texts.forEach(
                (_, s) => { if (this.#isStyleExported(s)) wrapStatistics[s.wrapStyle]++; }));

        if (Object.values(wrapStatistics).every((n) => n === 0)) {
            this.#exportedStyles().forEach((s) => wrapStatistics[s.wrapStyle]++);
        }

        const max = Math.max(...Object.values(wrapStatistics));
        let result = WrapStyle.Balanced;
        if (wrapStatistics[WrapStyle.Balanced] == max)
            result = WrapStyle.Balanced;
        if (wrapStatistics[WrapStyle.Greedy] == max)
            result = WrapStyle.Greedy;
        if (wrapStatistics[WrapStyle.NoWrap] == max)
            result = WrapStyle.NoWrap;
        return result;
    }

    toString(): string {
        this.#defaultWrapStyle = this.#computeDefaultWrapStyle(this.subs);
        const body = this.writeBody();
        if (this.#headerless) return body;
        else {
            const header = this.writeHeader(this.subs);
            const attachments = this.writeAttachments();
            return header + body + attachments;
        }
    }

    private writeBody() {
        let result = '';
        const reverseStyles = this.#exportedStyles().toReversed();
        const entries = this.#useEntries ?? this.subs.entries;
        for (const entry of entries) {
            const t0 = Basic.formatTimestamp(entry.start, 2);
            const t1 = Basic.formatTimestamp(entry.end, 2);
            for (const style of reverseStyles) {
                const text = entry.texts.get(style);
                if (!text) continue;
                const styleName = this.#styleNames.get(style);
                Debug.assert(styleName !== undefined);

                const assText = ASSString.serialize(text, style, {
                    defaultWrapStyle: this.#defaultWrapStyle,
                    pos: entry.positioning,
                    alignment: entry.alignment ?? undefined,
                });
                result += `Dialogue: ${entry.getLayer(style)},${t0},${t1},${styleName},,0,0,0,,${assText}\n`;
            }
        }
        return result;
    }

    private writeAttachments() {
        let result = '';
        if (this.#fonts.length > 0) {
            result += '\n[Fonts]\n';
            for (const f of this.#fonts) {
                result += `fontname: ${f.name}\n`;
                result += f.content + '\n\n';
            }
        }
        return result;
    }

    private writeHeader(subs: Subtitles) {
        const width = subs.metadata.width / subs.metadata.scalingFactor;
        const height = subs.metadata.height / subs.metadata.scalingFactor;


        let result =
`[Script Info]
; Script generated by subtle ${Basic.version}
ScriptType: v4.00+
YCbCr Matrix: ${subs.metadata.ycbcrMatrix || 'None'}
ScaledBorderAndShadow: yes
Title: ${subs.metadata.title}
PlayResX: ${width}
PlayResY: ${height}
LayoutResX: ${width}
LayoutResY: ${height}
WrapStyle: ${this.#defaultWrapStyle}

[V4+ Styles]
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding
`;
        for (const s of this.#exportedStyles()) {
            const styleName = this.#styleNames.get(s);
            Debug.assert(styleName !== undefined);

            result += `Style: ${styleName},`
                    + `${s.font == '' ? 'Arial' : s.font},${s.size},`
                    + `${toASSColor(s.color)},`
                    + `${toASSColor(s.color)},`
                    + `${toASSColor(s.outlineColor)},`
                    + `${toASSColor(s.shadowColor)},`
                    + `${s.styles.bold ? '-1' : '0'},`
                    + `${s.styles.italic ? '-1' : '0'},`
                    + `${s.styles.underline ? '-1' : '0'},`
                    + `${s.styles.strikethrough ? '-1' : '0'},`
                    + `100,100,0,0,1,`
                    + `${s.outline},${s.shadow},`
                    + `${s.alignment},`
                    + `${s.margin.left},${s.margin.right},`
                    + `${Math.max(s.margin.top, s.margin.bottom)},`
                    + `1\n`;
        }
        result += '\n' +
`[Events]
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n`;
        return result;
    }
}

// &HAABBGGRR
export function toASSColor(original: Color.ColorTypes) {
    const c = Color.to(original, 'srgb', { inGamut: true });
    const r = c.coords[0] ?? 0, g = c.coords[1] ?? 0, b = c.coords[2] ?? 0;
    const byte = (v: number) =>
        Math.max(0, Math.min(255, Math.round(v * 255)))
            .toString(16).toUpperCase().padStart(2, '0');
    return '&H'
        + byte(1 - (c.alpha ?? 1))
        + byte(b)
        + byte(g)
        + byte(r);
}

export function fromASSColor(raw: string): Color.PlainColorObject | null {
    const str = raw.trim().toUpperCase().replace(/&$/, '');
    if (!str.startsWith('&H')) return null;

    const hex = str.slice(2);
    if (!/^[0-9A-F]{6}$|^[0-9A-F]{8}$/.test(hex)) return null;

    const hasAlpha = hex.length === 8;
    const offset = hasAlpha ? 2 : 0;
    const alpha = hasAlpha
        ? 1 - Number.parseInt(hex.slice(0, 2), 16) / 255
        : 1;
    const b = Number.parseInt(hex.slice(offset, offset + 2), 16) / 255;
    const g = Number.parseInt(hex.slice(offset + 2, offset + 4), 16) / 255;
    const r = Number.parseInt(hex.slice(offset + 4, offset + 6), 16) / 255;

    return {
        space: Color.sRGB,
        coords: [r, g, b],
        alpha
    };
}

function parseASSSections(source: string): Map<string, string> {
    const normalized = source.replace(/^\uFEFF/, '').replaceAll('\r\n', '\n').replaceAll('\r', '\n');
    const sections = new Map<string, string>();
    const lines = normalized.split('\n');
    let currentSection: string | null = null;
    let currentLines: string[] = [];

    const flush = () => {
        if (currentSection !== null) {
            sections.set(currentSection, currentLines.join('\n'));
        }
    };

    for (const line of lines) {
        const match = /^\[([^\]\r\n]+)\][ \t]*$/.exec(line);
        if (match) {
            flush();
            currentSection = match[1].trim();
            currentLines = [];
        } else if (currentSection !== null) {
            currentLines.push(line);
        }
    }
    flush();
    return sections;
}

function getASSFormatFieldMap(section: string) {
    const fieldMapMatch = section.match(/^Format:\s*(.*)$/m);
    if (!fieldMapMatch) return null;
    return new Map(
        fieldMapMatch[1].split(/,/).map((x, i) => [x.trim(), i] as const));
}
