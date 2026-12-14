console.info('core/Subtitles loading');

import { Debug } from "@the_dissidents/tauri-debug";
import { SvelteMap } from "svelte/reactivity";
import { Filter, type MetricFilter } from "./Filter";
import { AlignMode, type LabelType } from "./Labels";
import { parseObjectZ } from "./Serialization";

import * as z from "zod/v4-mini";
import { ZColor } from "./Serialization";
import * as Color from "colorjs.io/fn";
import type { RichText } from "./RichText";
import { WrapStyle } from "../details/TextLayout";
import { LintProfile } from "./LintProfile";
import { CompatibilityEncodingId } from "./Compatibility";

export const ZStyleBase = z.object({
    name:                         z.string(),
    font:              z._default(z.string(), ''),
    size:              z._default(z.number().check(z.positive()), 72),
    color:             z._default(ZColor, Color.getColor('white')),
    outlineColor:      z._default(ZColor, Color.getColor('black')),
    outline:           z._default(z.number().check(z.gte(0)), 1),
    shadowColor:       z._default(ZColor, Color.getColor('black')),
    shadow:            z._default(z.number().check(z.gte(0)), 0),
    styles: z.object({
        bold:          z._default(z.boolean(), false),
        italic:        z._default(z.boolean(), false),
        underline:     z._default(z.boolean(), false),
        strikethrough: z._default(z.boolean(), false),
    }),
    margin: z.object({
        top:           z._default(z.number(), 10),
        bottom:        z._default(z.number(), 10),
        left:          z._default(z.number(), 10),
        right:         z._default(z.number(), 10),
    }),
    alignment:         z._default(z.enum(AlignMode), AlignMode.BottomCenter),
    wrapStyle:         z._default(z.enum(WrapStyle), WrapStyle.Balanced),
    defaultLayer:      z._default(z.int().check(z.nonnegative()), 0),
    hidden:            z._default(z.boolean(), false),

    // Special members.
    // We allow the value these two properties to be incompatible with the
    // current version when deserializing
    validator:         z._default(z.nullable(z.unknown()), null),
    lintProfile:       z._default(z.nullable(z.unknown()), null),
});

export const ZMetadata = z.object({
    title:          z._default(z.string(), ''),
    language:       z._default(z.string(), ''),
    width:          z._default(z.number().check(z.positive()), 1920),
    height:         z._default(z.number().check(z.positive()), 1080),
    scalingFactor:  z._default(z.number().check(z.positive()), 1),
    framerate:      z._default(z.nullable(z.number().check(z.positive())), null),
    playbackOffset: z._default(z.number(), 0),
    ycbcrMatrix:    z._default(z.string(), 'None'),
    special: z.object({
        untimedText:        z._default(z.string(), ''),
    }),
    uiState: z.object({
        tableScrollIndex:   z._default(z.int().check(z.nonnegative()), 0),
        timelineOffset:     z._default(z.nullable(z.number().check(z.nonnegative())), null),
        timelineScale:      z._default(z.nullable(z.number().check(z.positive())), null)
    }),
});

const ZStyleBaseWithoutSpecial = z.omit(ZStyleBase, { validator: true, lintProfile: true });

export type SubtitleStyle = z.infer<typeof ZStyleBaseWithoutSpecial> & {
    validator: MetricFilter | null,
    lintProfile: LintProfile | null,
};

export type SerializedSubtitleStyle = ReturnType<typeof SubtitleStyle.serialize>;

export const SubtitleStyle = {
    serialize(s: SubtitleStyle) {
        return {
            ...z.encode(ZStyleBaseWithoutSpecial, s),
            validator: s.validator ? Filter.serialize(s.validator) : null,
            lintProfile: s.lintProfile ? z.encode(LintProfile, s.lintProfile) : null,
        }
    },
    deserializeWithoutSpecial(obj: unknown) {
        const base = parseObjectZ(obj, ZStyleBaseWithoutSpecial, "ZStyleBase");
        return { ...base, validator: null, lintProfile: null };
    },
    clone(s: SubtitleStyle) {
        // is this structuredClone unnecessary?
        const x = structuredClone(z.encode(ZStyleBaseWithoutSpecial, s));
        return {
            ...z.decode(ZStyleBaseWithoutSpecial, x),
            validator: s.validator ? Filter.clone(s.validator) : null,
            lintProfile: s.lintProfile,
        };
    },
    new(name: string) {
        const state = $state(
            SubtitleStyle.deserializeWithoutSpecial({ name, styles: {}, margin: {} }));
        return state;
    }
};

export type SubtitleMetadata = z.infer<typeof ZMetadata>;

export const ZPositioning = z._default(z.union([
    z.null(),
    z.object({
        type: z.literal('absolute'),
        x: z.number(), y: z.number(),
    }),
]), null);

export type Positioning = z.infer<typeof ZPositioning>;

export class SubtitleEntry {
    label: LabelType = $state('none');
    texts = new SvelteMap<SubtitleStyle, RichText>();
    layers = new SvelteMap<SubtitleStyle, number>();
    start: number = $state(0);
    end: number = $state(0);
    positioning: Positioning = $state(null);
    alignment: AlignMode | null = $state(null);

    constructor(start: number, end: number)
    {
        this.start = start;
        this.end = end;
    }

    getLayer(style: SubtitleStyle): number {
        return this.layers.get(style) ?? style.defaultLayer;
    }
}

type MigrationInfo = 'none' | 'ASS' | 'text' | 'olderVersion' | 'newerVersion';

export class Subtitles {
    metadata: SubtitleMetadata = $state(Subtitles.#createMetadata());
    /** The order of the styles should be strictly the reverse of the ASS display order */
    styles: SubtitleStyle[] = $state([SubtitleStyle.new('default')]);
    entries: SubtitleEntry[] = [];

    compatibilityMode: CompatibilityEncodingId | null = $state(null);
    migrated: MigrationInfo = 'none';

    view = $state({
        perEntryColumns: ['startTime', 'endTime'],
        perChannelColumns: ['style', 'content'],
        tableShowHidden: true,
        timelineExcludeStyles: new WeakSet<SubtitleStyle>(),

        // internal
        activeChannel: null as SubtitleStyle | null,

        timelineShowHidden: false,
        editorShowHidden: false,
    });

    static #createMetadata(): SubtitleMetadata {
        return ZMetadata.parse({
            special: {},
            uiState: {},
        });
    }

    /** Note: only copies styles from base */
    constructor(base?: Subtitles) {
        if (base) {
            this.styles = base.styles.map((x) => {
                const clone = $state(SubtitleStyle.clone(x));
                return clone;
            });
        }
    }

    removeEntry(ent: SubtitleEntry) {
        const i = this.entries.indexOf(ent);
        if (i < 0) {
            void Debug.warn(i);
            return Debug.early();
        }
        this.entries.splice(i, 1);
    }

    debugTestIntegrity() {
        // eslint-disable-next-line @typescript-eslint/no-explicit-any
        const isProxy = (suspect: any) => {
            const randField = crypto.randomUUID();
            const obj = {};
            suspect[randField] = obj;

            const result = suspect[randField] !== obj;
            delete suspect[randField];

            return result;
        }

        let ok = true;
        for (const style of this.styles) {
            if (!isProxy(style)) {
                void Debug.warn(`debugTestIntegrity: style is not a proxy: ${style.name}`);
                console.log(style);
                ok = false;
            }
        }
        const map = new Map<SubtitleStyle, number>();
        this.entries.forEach((ent, i) => {
            if (ent.texts.size == 0)
                void Debug.warn(`debugTestIntegrity: entry with no channels at ${i}`);
            for (const [style, _] of ent.texts) {
                if (!this.styles.includes(style)) {
                    map.set(style, (map.get(style) ?? 0) + 1);
                    ok = false;
                }
            }
        });
        for (const [style, n] of map) {
            void Debug.warn(`debugTestIntegrity: entry style not found in styles: ${style.name}${n > 1 ? ` [${n} times]` : ''}`);
            console.log(style);
        }
        return ok;
    }
}
