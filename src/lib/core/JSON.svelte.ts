import { Debug } from "@the_dissidents/tauri-debug";
import { SubtitleEntry, Subtitles, SubtitleStyle, ZMetadata, ZStyleBase, ZPositioning } from "./Subtitles.svelte";
import { type SubtitleFormat, type SubtitleParser } from "./formats/Format";
import { AlignMode, LABEL_TYPES } from "./Labels";
import { DeserializationError, parseObjectZ } from "./Serialization";
import { Filter, Metrics } from "./Filter";
import { SvelteSet } from "svelte/reactivity";

import * as z from "zod/v4-mini";
import { ZRichText } from "./RichText";
import { LintProfile } from "./LintProfile";
import { CompatibilityEncodingId } from "./Compatibility";

/**
 * Version details:
 *  - 000400 (major) styles includes defaultStyle, which is just a name; channels are unordered
 *  - 000402 (minor) styles have validators
 *  - 000403 (minor) scaling factor in metadata
 *  - 000404 (minor) view in archive
 *  - 000501 (minor) timelineActiveChannel in view
 *  - 000502 (minor) uiState structure in metadata
 *  - 000503 (minor) shadow color in style
 *  - 000700 (major) inline formatting through RichText
 *                   wrapStyle in style
 *                   positioning and alignment in entry
 *  - 000706 (minor) styles have lint profiles
 *  - 000710 (minor) metadata has `framerate`
 *  - 000800 (major) styles have `hidden`
 *                   merge `timelineActiveChannel` and focused style
 *  - 000801 (minor) metadata has `playbackOffset`
 *  - 000802 (minor) metadata has `compatibility`
 */
export const SubtitleFormatVersion = '000802';
export const SubtitleCompatibleVersion = '000800';

export type JSONParseMessage = {
    type: 'fixed-style',
    category: 'fixed',
    name: string,
    occurrence: number
} | {
    type: 'incompatible-filter',
    category: 'incompatible',
    name: string,
} | {
    type: 'incompatible-linter',
    category: 'incompatible',
    name: string,
} | {
    type: 'migrated-older',
    category: 'migrated',
    from: string,
} | {
    type: 'migrated-newer',
    category: 'migrated',
    from: string
};

const ZView = z.object({
    activeChannel: z._default(z.nullable(z.string()), null),

    perEntryColumns: z.array(z.string()),
    perChannelColumns: z.array(z.string()),
    tableShowHidden: z._default(z.boolean(), true),
    timelineExcludeStyles: z.array(z.string()),
    timelineShowHidden: z._default(z.boolean(), false),
    editorShowHidden: z._default(z.boolean(), false),
});

function serializeView(sub: Subtitles): z.infer<typeof ZView> {
    return {
        perEntryColumns: sub.view.perEntryColumns,
        perChannelColumns: sub.view.perChannelColumns,
        tableShowHidden: sub.view.tableShowHidden,
        timelineExcludeStyles: sub.styles
            .filter((x) => sub.view.timelineExcludeStyles.has(x))
            .map((x) => x.name),
        activeChannel: sub.styles
            .find((x) => x == sub.view.activeChannel)?.name ?? null,
        timelineShowHidden: sub.view.timelineShowHidden,
        editorShowHidden: sub.view.editorShowHidden,
    };
}

const ZEntry = z.object({
    start: z.number(),
    end: z.number(),
    label: z.enum(LABEL_TYPES),
    layer: z._default(z.int().check(z.nonnegative()), 0),
    layers: z.optional(z.array(z.readonly(z.tuple([
        z.string(),
        z.int().check(z.nonnegative())
    ])))),
    pos: z._default(ZPositioning, null),
    align: z.optional(z.enum(AlignMode)),
    texts: z.array(z.readonly(z.tuple([
        z.string(),
        ZRichText
    ])))
});

function serializeEntry(entry: SubtitleEntry): z.infer<typeof ZEntry> {
    Debug.assert(Number.isFinite(entry.start));
    Debug.assert(Number.isFinite(entry.end))
    return {
        start: entry.start,
        end: entry.end,
        label: entry.label,
        layer: 0,
        layers: entry.layers.size > 0
            ? [...entry.layers.entries()].map(([style, layer]) => [style.name, layer] as const)
            : undefined,
        pos: entry.positioning,
        align: entry.alignment ?? undefined,
        texts: [...entry.texts.entries()]
            .map(([style, text]) => [style.name, text] as const)
    }
}

const ZDocument = z.object({
    version: z.string(),
    compatibilityMode: z._default(z.nullable(CompatibilityEncodingId), null),
    metadata: ZMetadata,
    view: ZView,
    styles: z.array(ZStyleBase),
    entries: z.array(ZEntry)
});

export class JSONParser implements SubtitleParser {
    #obj: z.infer<typeof ZDocument>;
    #messages: JSONParseMessage[] = [];
    #subs: Subtitles;

    #duplicatedStyles = new Map<SubtitleStyle, SubtitleStyle[]>();

    constructor(source: string) {
        const jsonObj = JSON.parse(source);
        this.#obj = parseObjectZ(jsonObj, ZDocument, 'JSON document');

        this.#subs = new Subtitles();

        if (this.#obj.version > SubtitleFormatVersion) {
            this.#subs.migrated = 'newerVersion';
            this.#messages.push({
                type: 'migrated-newer',
                category: 'migrated',
                from: this.#obj.version
            });
        } else if (this.#obj.version < SubtitleCompatibleVersion) {
            this.#messages.push({
                type: 'migrated-older',
                category: 'migrated',
                from: this.#obj.version
            });
        }

        this.#subs.metadata = this.#obj.metadata;
        this.#subs.compatibilityMode = this.#obj.compatibilityMode;
        this.#parseStyles();
        this.#parseView();

        const entries = this.#obj.entries;
        if (!Array.isArray(entries))
            throw new DeserializationError('missing properties');
        this.#subs.entries = entries
            .map((x) => this.#parseEntry(x))
            .filter((x) => x.texts.size > 0);

        for (const [k, v] of this.#duplicatedStyles)
            this.#messages.push({
                type: 'fixed-style',
                category: 'fixed',
                name: k.name,
                occurrence: v.length
            });
    }

    decode() {
        return { messages: this.#messages, subs: this.#subs };
    }

    #parseView() {
        if (!this.#obj.view) return;
        const sv = this.#obj.view;

        this.#subs.view.tableShowHidden = sv.tableShowHidden;
        this.#subs.view.timelineShowHidden = sv.timelineShowHidden;

        this.#subs.view.perEntryColumns = sv.perEntryColumns.filter(
            (x) => x in Metrics && Metrics[x].context == 'entry');
        this.#subs.view.perChannelColumns = sv.perChannelColumns.filter(
            (x) => x in Metrics &&
                (Metrics[x].context == 'channel' || Metrics[x].context == 'style'));

        const styleMap = new Map(this.#subs.styles.map((x) => [x.name, x]));
        if (sv.timelineExcludeStyles.some((x) => !styleMap.has(x)))
            void Debug.warn('invalid item(s) in timelineExcludeStyles');
        this.#subs.view.timelineExcludeStyles =
            new SvelteSet(sv.timelineExcludeStyles.flatMap((x) => styleMap.get(x) ?? []));

        if (sv.activeChannel) {
            if (!styleMap.has(sv.activeChannel))
                void Debug.warn('invalid activeChannel');
            else
                this.#subs.view.activeChannel = styleMap.get(sv.activeChannel)!;
        }
    }

    #parseStyles() {
        const parsedStyles = this.#obj.styles;
        this.#subs.styles = parsedStyles.map((x) => {
            const style = $state({ ...x, validator: null, lintProfile: null });
            return style;
        });

        // now go back and add validators
        // since parsing filters requires access to all the styles
        parsedStyles.forEach((x) => {
            const s = this.#subs.styles.find((y) => x.name == y.name)!;
            try {
                if (x.validator)
                    s.validator = Filter.deserialize(x.validator, this.#subs);
            } catch {
                this.#messages.push({ type: 'incompatible-filter', category: 'incompatible', name: x.name });
            }

            try {
                if (x.lintProfile)
                    s.lintProfile = z.parse(LintProfile, x.lintProfile);
            } catch {
                this.#messages.push({ type: 'incompatible-linter', category: 'incompatible', name: x.name });
            }
        });
    }

    #createDuplicateStyle(from: SubtitleStyle) {
        for (let i = 1; ; i++) {
            const name = from.name + ` (${i})`;
            if (!this.#subs.styles.find((x) => x.name == name)) {
                const style = $state(SubtitleStyle.clone(from));
                style.name = name;
                this.#subs.styles.push(style);
                return style;
            }
        }
    }

    #parseEntry(obj: z.infer<typeof ZEntry>): SubtitleEntry {
        const entry = new SubtitleEntry(obj.start, obj.end);
        entry.label = obj.label;
        entry.positioning = obj.pos;
        entry.alignment = obj.align ?? null;

        for (const [styleName, text] of obj.texts) {
            let style = this.#subs.styles.find((x) => x.name == styleName);
            if (!style) throw new DeserializationError(`invalid style name: ${styleName}`);

            if (entry.texts.has(style)) {
                void Debug.warn(`note: style appeared multiple times in one entry: ${styleName}: in`, obj);

                const duplicated = this.#duplicatedStyles.get(style);
                let found: SubtitleStyle | undefined;
                if (duplicated) {
                    found = duplicated.find((x) => !entry.texts.has(x));
                    if (!found) {
                        found = this.#createDuplicateStyle(style);
                        duplicated.push(found);
                        void Debug.debug('migrate: new duplicate style:', found.name);
                    }
                } else {
                    found = this.#createDuplicateStyle(style);
                    this.#duplicatedStyles.set(style, [found]);
                    void Debug.debug('migrate: new duplicate style:', found.name);
                }
                style = found;
            }
            entry.texts.set(style, text);
        }

        if (obj.layers) {
            for (const [styleName, layer] of obj.layers) {
                const style = this.#subs.styles.find((x) => x.name == styleName);
                if (style) entry.layers.set(style, layer);
            }
        } else if (obj.layer > 0) {
            for (const style of entry.texts.keys())
                entry.layers.set(style, obj.layer);
        }
        return entry;
    }
}

export const JSONSubtitles = {
    detect(source) {
        if (typeof source !== 'string') return false;
        try {
            JSON.parse(source);
            return true;
        } catch {
            return false;
        }
    },

    parse(source) {
        return new JSONParser(source as string);
    },

    write(subs) {
        const options = {useEntries: undefined as SubtitleEntry[] | undefined};
        const obj = {
            useEntries(e: SubtitleEntry[]) {
                options.useEntries = e;
                return obj;
            },
            toString: () => JSON.stringify({
                version: SubtitleFormatVersion,
                compatibilityMode: subs.compatibilityMode,
                metadata: subs.metadata,
                styles: subs.styles.map((x) => SubtitleStyle.serialize(x)),
                view: serializeView(subs),
                entries: (options.useEntries ?? subs.entries)
                    .map((x) => serializeEntry(x)),
            } satisfies z.input<typeof ZDocument>) // , undefined, 2)
        }
        return obj;
    }
} satisfies SubtitleFormat;
