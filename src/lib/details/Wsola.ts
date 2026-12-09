export type WsolaParams = {
    windowSize: number;
    hopSize: number;
    searchRadius: number;
    corrStep: number;
};

type OutputSegment = {
    startTime: number;
    endTime: number;
    totalSamples: number;
    consumed: number;
};

/**
 * Derive WSOLA window, hop, search radius, and correlation stride from sample rate,
 * clamped to keep latency and CPU usage well-bounded across 16 kHz – 192 kHz streams.
 */
export function computeWsolaParams(sampleRate: number): WsolaParams {
    const safeRate = Number.isFinite(sampleRate) && sampleRate > 0 ? sampleRate : 48000;
    // Target ~11 ms hop (~22 ms window), clamped to [256, 2048] and rounded to an even hop
    // so windowSize = 2 * hopSize preserves 50%-overlap Hann COLA.
    const clampedHop = Math.min(2048, Math.max(256, Math.round(safeRate * 0.011)));
    const hopSize = clampedHop & ~1;
    const windowSize = hopSize * 2;
    // Target ~4 ms search radius, clamped to [64, 512] samples.
    const searchRadius = Math.min(512, Math.max(64, Math.round(safeRate * 0.004)));
    // Scale correlation stride with sample rate (~4 at 48 kHz).
    const corrStep = Math.max(1, Math.round(safeRate / 12000));
    return { windowSize, hopSize, searchRadius, corrStep };
}

/**
 * Mono WSOLA (Waveform Similarity Overlap-Add) pitch-preserving time-stretcher.
 * Keeps per-hop media timestamps so playback progress can be interpolated at every
 * output quantum rather than stepping once per synthesized hop.
 */
export class WsolaTimeStretcher {
    readonly #sampleRate: number;
    readonly #params: WsolaParams;
    readonly #hann: Float32Array;
    readonly #prevTail: Float32Array;

    #playbackRate: number;
    #inQueue: Float32Array;
    #inQueueLen = 0;
    #inQueueHeadTime?: number;
    #analysisOffset = 0;
    #hasPrevTail = false;

    #outQueue: Float32Array;
    #outRead = 0;
    #outWrite = 0;
    #outSegments: OutputSegment[] = [];
    #playedTime?: number;

    constructor(sampleRate: number, playbackRate = 1) {
        this.#sampleRate = Number.isFinite(sampleRate) && sampleRate > 0 ? sampleRate : 48000;
        this.#params = computeWsolaParams(this.#sampleRate);
        this.#playbackRate = Math.min(4, Math.max(0.25, playbackRate));

        const { windowSize, hopSize } = this.#params;
        this.#hann = new Float32Array(windowSize);
        for (let i = 0; i < windowSize; i++) {
            this.#hann[i] = 0.5 * (1 - Math.cos((2 * Math.PI * i) / (windowSize - 1)));
        }
        this.#prevTail = new Float32Array(hopSize);
        this.#inQueue = new Float32Array(windowSize * 8);
        this.#outQueue = new Float32Array(hopSize * 4);
    }

    get params(): Readonly<WsolaParams> {
        return this.#params;
    }

    get windowSize(): number {
        return this.#params.windowSize;
    }

    get hopSize(): number {
        return this.#params.hopSize;
    }

    get searchRadius(): number {
        return this.#params.searchRadius;
    }

    get playbackRate(): number {
        return this.#playbackRate;
    }

    get inputLength(): number {
        return this.#inQueueLen;
    }

    get bufferedOutputSamples(): number {
        return this.#outWrite - this.#outRead;
    }

    get headTime(): number | undefined {
        return this.#outSegments[0]?.startTime ?? this.#inQueueHeadTime;
    }

    /**
     * Exact media timestamp corresponding to the next output sample to be played,
     * accounting for samples currently queued in the output buffer.
     */
    get currentTime(): number | undefined {
        if (this.#playedTime !== undefined) {
            return this.#playedTime;
        }
        const seg = this.#outSegments[0];
        if (seg !== undefined) {
            return seg.startTime + (seg.endTime - seg.startTime) * (seg.consumed / seg.totalSamples);
        }
        if (this.#inQueueHeadTime !== undefined) {
            return this.#inQueueHeadTime + this.#analysisOffset / this.#sampleRate;
        }
        return undefined;
    }

    /**
     * Update playback rate without discarding queued input or already-synthesized output.
     */
    setPlaybackRate(rate: number) {
        this.#playbackRate = Math.min(4, Math.max(0.25, rate));
    }

    /**
     * Discard all buffered input, synthesized output, and overlap state (use on seek/clear).
     */
    reset() {
        this.#inQueueLen = 0;
        this.#inQueueHeadTime = undefined;
        this.#analysisOffset = 0;
        this.#hasPrevTail = false;
        this.#outRead = 0;
        this.#outWrite = 0;
        this.#outSegments = [];
        this.#playedTime = undefined;
    }

    /**
     * Append raw mono PCM samples to the analysis input queue.
     */
    pushInput(samples: Float32Array, startTime: number) {
        if (samples.length === 0) return;
        if (this.#inQueueLen === 0) {
            this.#inQueueHeadTime = startTime;
        }
        const requiredCap = this.#inQueueLen + samples.length;
        if (requiredCap > this.#inQueue.length) {
            const grown = new Float32Array(Math.max(requiredCap, this.#inQueue.length * 2));
            grown.set(this.#inQueue.subarray(0, this.#inQueueLen));
            this.#inQueue = grown;
        }
        this.#inQueue.set(samples, this.#inQueueLen);
        this.#inQueueLen += samples.length;
    }

    /**
     * Extract unconsumed raw input samples from the current analysis position onward so they
     * can be handed back to a 1x passthrough queue without skipping audio. Any remaining
     * synthesized samples in the output buffer are preserved to finish playing smoothly.
     */
    drainRemainingInput(): { samples: Float32Array; time: number } | null {
        if (this.#inQueueLen === 0 || this.#inQueueHeadTime === undefined) {
            this.#inQueueLen = 0;
            this.#inQueueHeadTime = undefined;
            this.#analysisOffset = 0;
            this.#hasPrevTail = false;
            return null;
        }
        const startIdx = Math.min(this.#inQueueLen, Math.max(0, Math.round(this.#analysisOffset)));
        const remainingLen = this.#inQueueLen - startIdx;
        const result = remainingLen > 0
            ? {
                samples: this.#inQueue.slice(startIdx, this.#inQueueLen),
                time: this.#inQueueHeadTime + startIdx / this.#sampleRate,
            }
            : null;

        this.#inQueueLen = 0;
        this.#inQueueHeadTime = undefined;
        this.#analysisOffset = 0;
        this.#hasPrevTail = false;
        return result;
    }

    /**
     * Synthesize one hop of time-stretched audio into the output buffer.
     * Returns false when not enough input samples are buffered yet.
     */
    synthesizeHop(): boolean {
        const { windowSize, hopSize, searchRadius, corrStep } = this.#params;
        const nom = Math.round(this.#analysisOffset);
        if (nom + windowSize > this.#inQueueLen) {
            return false;
        }

        let best = nom;
        if (this.#hasPrevTail) {
            const minPos = Math.max(0, nom - searchRadius);
            const maxPos = Math.min(this.#inQueueLen - windowSize, nom + searchRadius);
            let bestScore = -Infinity;
            for (let cand = minPos; cand <= maxPos; cand += 2) {
                let dot = 0;
                let energy = 1e-9;
                for (let i = 0; i < hopSize; i += corrStep) {
                    const a = this.#prevTail[i];
                    const b = this.#inQueue[cand + i];
                    dot += a * b;
                    energy += b * b;
                }
                const score = dot / Math.sqrt(energy);
                if (score > bestScore) {
                    bestScore = score;
                    best = cand;
                }
            }
        }

        if (this.#outWrite + hopSize > this.#outQueue.length) {
            const remaining = this.#outWrite - this.#outRead;
            if (remaining > 0) {
                this.#outQueue.copyWithin(0, this.#outRead, this.#outWrite);
            }
            this.#outRead = 0;
            this.#outWrite = remaining;
            if (this.#outWrite + hopSize > this.#outQueue.length) {
                const grown = new Float32Array(Math.max(this.#outWrite + hopSize, this.#outQueue.length * 2));
                grown.set(this.#outQueue.subarray(0, this.#outWrite));
                this.#outQueue = grown;
            }
        }

        const outBase = this.#outWrite;
        if (this.#hasPrevTail) {
            for (let i = 0; i < hopSize; i++) {
                this.#outQueue[outBase + i] =
                    this.#prevTail[i] + this.#inQueue[best + i] * this.#hann[i];
            }
        } else {
            for (let i = 0; i < hopSize; i++) {
                this.#outQueue[outBase + i] = this.#inQueue[best + i];
            }
        }
        this.#outWrite += hopSize;

        for (let i = 0; i < hopSize; i++) {
            this.#prevTail[i] = this.#inQueue[best + hopSize + i] * this.#hann[hopSize + i];
        }
        this.#hasPrevTail = true;

        const hopStartTime = this.#inQueueHeadTime !== undefined
            ? this.#inQueueHeadTime + this.#analysisOffset / this.#sampleRate
            : undefined;

        this.#analysisOffset += hopSize * this.#playbackRate;

        if (hopStartTime !== undefined && this.#inQueueHeadTime !== undefined) {
            const hopEndTime = this.#inQueueHeadTime + this.#analysisOffset / this.#sampleRate;
            this.#outSegments.push({
                startTime: hopStartTime,
                endTime: hopEndTime,
                totalSamples: hopSize,
                consumed: 0,
            });
            if (this.#playedTime === undefined) {
                this.#playedTime = hopStartTime;
            }
        }

        const drop = Math.floor(this.#analysisOffset) - searchRadius;
        if (drop > 0) {
            const actualDrop = Math.min(drop, this.#inQueueLen);
            const remain = this.#inQueueLen - actualDrop;
            if (remain > 0) {
                this.#inQueue.copyWithin(0, actualDrop, this.#inQueueLen);
            }
            this.#inQueueLen = remain;
            this.#analysisOffset -= actualDrop;
            if (this.#inQueueHeadTime !== undefined) {
                this.#inQueueHeadTime += actualDrop / this.#sampleRate;
            }
        }
        return true;
    }

    /**
     * Pull up to `dest.length` samples into `dest` scaled by `volume`.
     * When `allowSynthesize` is true, requests additional input via `pullMore` and synthesizes
     * hops as needed; when false, only drains already-synthesized output samples.
     * Returns the number of samples written to `dest`.
     */
    pullOutput(
        dest: Float32Array,
        volume = 1,
        pullMore?: (neededInputSamples: number) => void,
        allowSynthesize = true,
    ): number {
        if (allowSynthesize) {
            const { windowSize, searchRadius } = this.#params;
            while (this.#outWrite - this.#outRead < dest.length) {
                const needed = Math.round(this.#analysisOffset) + windowSize + searchRadius + 16;
                pullMore?.(needed);
                if (!this.synthesizeHop()) break;
            }
        }

        const available = Math.min(dest.length, this.#outWrite - this.#outRead);
        for (let i = 0; i < available; i++) {
            dest[i] = this.#outQueue[this.#outRead + i] * volume;
        }
        this.#outRead += available;
        if (this.#outRead === this.#outWrite) {
            this.#outRead = 0;
            this.#outWrite = 0;
        }

        if (available > 0) {
            this.#advanceTimestamps(available);
        }
        return available;
    }

    #advanceTimestamps(consumedSamples: number) {
        let remaining = consumedSamples;
        let lastEndedTime: number | undefined;

        while (remaining > 0 && this.#outSegments.length > 0) {
            const seg = this.#outSegments[0];
            const segAvail = seg.totalSamples - seg.consumed;
            if (remaining >= segAvail) {
                remaining -= segAvail;
                lastEndedTime = seg.endTime;
                this.#outSegments.shift();
            } else {
                seg.consumed += remaining;
                remaining = 0;
            }
        }

        if (this.#outSegments.length > 0) {
            const seg = this.#outSegments[0];
            this.#playedTime =
                seg.startTime + (seg.endTime - seg.startTime) * (seg.consumed / seg.totalSamples);
        } else if (lastEndedTime !== undefined) {
            this.#playedTime = lastEndedTime;
        }
    }
}
