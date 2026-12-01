import type { Diagnostic } from "./Common";

import { unwrapFunctionStore, _ } from 'svelte-i18n';
const $_ = unwrapFunctionStore(_);

/**
 * Reports characters that the target legacy encoding cannot represent.
 *
 * `encodable` is the set returned by the backend, or `null` when the encoding supports all
 * Unicode scalar values (in which case there is nothing to report).
 */
export class UnsupportedCharacterLinter {
    constructor(
        private readonly encoding: string,
        private readonly encodable: ReadonlySet<number> | null
    ) {}

    /**
     * Distinct characters of `text` that the target encoding cannot represent, with the
     * number of occurrences of each. Useful for summarizing a whole export at once.
     */
    unsupportedCharacters(text: string): Map<string, number> {
        const result = new Map<string, number>();
        if (this.encodable === null) return result;

        for (const ch of text) {
            const code = ch.codePointAt(0)!;
            if (!this.encodable.has(code))
                result.set(ch, (result.get(ch) ?? 0) + 1);
        }
        return result;
    }

    check(text: string): Diagnostic[] {
        if (this.encodable === null) return [];

        const result: Diagnostic[] = [];
        let offset = 0;
        for (const ch of text) {
            const code = ch.codePointAt(0)!;
            if (!this.encodable.has(code)) result.push({
                start: offset, to: offset + ch.length,
                type: 'encoding',
                description: $_('compatlint.unsupported-character', { values: {
                    char: ch,
                    code: code.toString(16).toUpperCase().padStart(4, '0'),
                    encoding: this.encoding,
                }})
            });
            offset += ch.length;
        }
        return result;
    }
}
