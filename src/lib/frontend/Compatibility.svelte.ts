import { _ } from 'svelte-i18n';

import { MAPI } from "../API";
import { COMPATIBILITY_ENCODINGS, CompatibilityEncodingId } from "../core/Compatibility";
import { Debug } from "../Debug";
import { UnsupportedCharacterLinter } from "../linter/Encoding";

import { ChangeType, Source } from "./Source.svelte";
import { get } from 'svelte/store';

const charsets = new Map<string, ReadonlySet<number> | null>();
const linters = new Map<string, UnsupportedCharacterLinter>();
const loading = new Map<string, Promise<void>>();

export const Compatibility = {
    loadCharset(encoding: CompatibilityEncodingId) {
        if (charsets.has(encoding)) return;
        const existing = loading.get(encoding);
        if (existing) return existing;

        const promise = (async () => {
            try {
                const codepoints = await MAPI.encodableCodepoints(encoding);
                const set = codepoints === null ? null : new Set(codepoints);
                charsets.set(encoding, set);
                linters.set(encoding,
                    new UnsupportedCharacterLinter(COMPATIBILITY_ENCODINGS[encoding], set));

                // The linter becomes available asynchronously; ask the table and the entry editor
                // to run their lint passes again now that we can actually check characters.
                if (Source.subs.compatibilityMode === encoding)
                    Source.onSubtitlesChanged.dispatch(ChangeType.LintProfile);
            } catch (e) {
                await Debug.forwardError(e);
            } finally {
                loading.delete(encoding);
            }
        })();
        loading.set(encoding, promise);
        return promise;
    },

    getLinter(): UnsupportedCharacterLinter | undefined {
        const compat = Source.subs.compatibilityMode;
        if (!compat) return undefined;

        if (!charsets.has(compat)) {
            void this.loadCharset(compat);
            return undefined;
        }
        return linters.get(compat);
    },

    update(patch: CompatibilityEncodingId | null) {
        if (patch === Source.subs.compatibilityMode) return Debug.early();
        Source.subs.compatibilityMode = patch;
        if (patch !== null) void this.loadCharset(patch);
        void Source.markChanged(ChangeType.LintProfile, get(_)('c.compatibility'));
    },
};
