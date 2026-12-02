import { _ } from 'svelte-i18n';

import { MAPI } from "../API";
import { COMPATIBILITY_ENCODINGS, CompatibilityEncodingId } from "../core/Compatibility";
import { Debug } from "@the_dissidents/tauri-debug";
import { UnsupportedCharacterLinter } from "../linter/Encoding";

import { ChangeType, Source } from "./Source.svelte";
import { get } from 'svelte/store';

const charsets = new Map<string, ReadonlySet<number> | null>();
const linters = new Map<string, UnsupportedCharacterLinter>();
const loading = new Map<string, Promise<void>>();
/** Encodings whose charset could not be fetched; we do not retry them forever. */
const failed = new Set<string>();

/**
 * Bumped whenever a charset finishes loading (successfully or not), so that readers of
 * `checkText` in a `$derived` recompute once the information becomes available.
 */
let charsetVersion = $state(0);

export type EncodingCheck =
    | { state: 'ok' }
    | { state: 'loading' }
    /** The charset could not be loaded, so we cannot tell. */
    | { state: 'unavailable' }
    | { state: 'unsupported', chars: Map<string, number> };

export const Compatibility = {
    loadCharset(encoding: CompatibilityEncodingId) {
        if (charsets.has(encoding) || failed.has(encoding)) return;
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
                failed.add(encoding);
                await Debug.forwardError(e);
            } finally {
                loading.delete(encoding);
                charsetVersion++;
            }
        })();
        loading.set(encoding, promise);
        return promise;
    },

    /** The linter for `encoding`, loading its charset if needed. */
    getLinterFor(encoding: CompatibilityEncodingId)
        : UnsupportedCharacterLinter | undefined {
        if (!charsets.has(encoding)) {
            if (!failed.has(encoding)) void this.loadCharset(encoding);
            return undefined;
        }
        return linters.get(encoding);
    },

    getLinter(): UnsupportedCharacterLinter | undefined {
        const compat = Source.subs.compatibilityMode;
        if (!compat) return undefined;
        return this.getLinterFor(compat);
    },

    /**
     * Checks whether `text` can be represented in `encoding`. Call from a `$derived` (or
     * any other reactive context) to be notified when the charset finishes loading.
     */
    checkText(encoding: CompatibilityEncodingId | null, text: string): EncodingCheck {
        if (!encoding) return { state: 'ok' };

        // Subscribe to charset loading: this read must happen in a reactive context.
        void charsetVersion;

        if (failed.has(encoding)) return { state: 'unavailable' };
        const linter = this.getLinterFor(encoding);
        if (!linter) return { state: 'loading' };
        const chars = linter.unsupportedCharacters(text);
        return chars.size == 0 ? { state: 'ok' } : { state: 'unsupported', chars };
    },

    update(patch: CompatibilityEncodingId | null) {
        if (patch === Source.subs.compatibilityMode) return Debug.early();
        Source.subs.compatibilityMode = patch;
        if (patch !== null) void this.loadCharset(patch);
        void Source.markChanged(ChangeType.LintProfile, get(_)('c.compatibility'));
    },
};
