console.info('Basic loading');

import { Debug } from '@the_dissidents/tauri-debug';
import { path } from "@tauri-apps/api";
import * as os from "@tauri-apps/plugin-os";
import * as fs from "@tauri-apps/plugin-fs";
import { getVersion } from "@tauri-apps/api/app";

let version = '?';
void getVersion().then((x) => version = x);

import * as Color from "colorjs.io/fn";
Color.ColorSpace.register(Color.sRGB);
Color.ColorSpace.register(Color.HSL);
Color.ColorSpace.register(Color.OKLCH);

const osType = os.type(),
      pathSeparator = path.sep(),
      ctrlKey = os.type() == 'macos' ? 'Meta' : 'Control';

export type TypedArray = Int8Array | Uint8Array | Int16Array | Uint16Array | Int32Array | Uint32Array | Uint8ClampedArray | Float32Array | Float64Array;

export class TimeoutError extends Error {
    constructor() {
        super('timeout');
        this.name = 'TimeoutError';
    }
}

export const Basic = {
    get version() { return version; },
    get platform() { return os.platform(); },
    get architecture() { return os.arch(); },
    get osVersion() { return os.version(); },
    get osType() { return osType; },
    get pathSeparator() { return pathSeparator; },
    get ctrlKey() { return ctrlKey; },

    approx(a: number, b: number, d: number) {
        return Math.abs(a - b) < d;
    },

    getFilename(p: string) {
        return p.split(Basic.pathSeparator).at(-1);
    },

    escapeRegexp(str: string) {
        return str.replace(/[\\^$.*+?()[\]{}|]/g, '\\$&');
    },

    splitPrintingWords(str: string): string[] {
        return str.split(/(\n)/u).flatMap((x) => x.split(
            // eslint-disable-next-line no-control-regex
            /(?<=[^\u4E00-\u9FFF])(?=[\u4E00-\u9FFF])|(?<= )|(?<=[\u4E00-\u9FFF])(?=[\u0000-\u00FF\u4E00-\u9FFF])/u));
    },

    timeout<T>(t: number, p: Promise<T>): Promise<T> {
        return Promise.race([p,
            new Promise<T>((_, reject) => setTimeout(() => reject(new TimeoutError()), t))]);
    },

    /**
     * Resolves in `n` milliseconds using `setTimeout`.
     */
    wait(n: number) {
        return new Promise<void>((resolve) => setTimeout(() => resolve(), n));
    },

    parseTimestamp: (t: string) => {
        const reg = /(\d+):(\d+):(\d+)[,.](\d+)/;
        const match = reg.exec(t);
        if (!match) return null;
        const h = parseInt(match[1]),
              m = parseInt(match[2]),
              s = parseFloat(match[3] + '.' + match[4]);
        const result = h * 3600 + m * 60 + s;
        if (isNaN(result)) return null;
        return result;
    },

    formatTimestamp: (t: number, n: number = 3, char = '.') => {
        if (t < 0) void Debug.warn('timestamp < 0:', t);
        if (!isFinite(t)) void Debug.warn('timestamp not finite:', t);

        const fixedStr = Math.max(0, t).toFixed(n);
        const [intStr, fracStr = ''] = fixedStr.split('.');

        const totalSeconds = parseInt(intStr, 10);
        const h = Math.floor(totalSeconds / 3600).toString().padStart(2, '0');
        const m = Math.floor((totalSeconds % 3600) / 60).toString().padStart(2, '0');
        const s = (totalSeconds % 60).toString().padStart(2, '0');

        const frac = n > 0 ? `${char}${fracStr.padStart(n, '0')}` : ``;
        return `${h}:${m}:${s}${frac}`;
    },

    normalizeNewlines: (s: string) => {
        return s.replaceAll('\r\n', '\n').replaceAll('\r', '\n');
    },

    async ensureConfigDirectoryExists() {
        const configDir = await path.appConfigDir();
        if (!await fs.exists(configDir))
            await fs.mkdir(configDir, {recursive: true});
    }
}
