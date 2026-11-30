import { describe, it, expect } from 'vitest';
import { computeWsolaParams, WsolaTimeStretcher } from '../lib/details/Wsola';

function makeSineWave(sampleRate: number, freqHz: number, durationSec: number): Float32Array {
    const length = Math.round(sampleRate * durationSec);
    const out = new Float32Array(length);
    for (let i = 0; i < length; i++) {
        out[i] = Math.sin((2 * Math.PI * freqHz * i) / sampleRate);
    }
    return out;
}

function estimateFreqHz(samples: Float32Array, sampleRate: number): number {
    let crossings = 0;
    for (let i = 1; i < samples.length; i++) {
        if (samples[i - 1] <= 0 && samples[i] > 0) {
            crossings++;
        }
    }
    return crossings / (samples.length / sampleRate);
}

describe('computeWsolaParams', () => {
    it('derives proportional parameters for standard sample rates', () => {
        const p48 = computeWsolaParams(48000);
        expect(p48.windowSize).toBe(p48.hopSize * 2);
        expect(p48.hopSize % 2).toBe(0);
        expect(p48.windowSize).toBeGreaterThanOrEqual(960);
        expect(p48.windowSize).toBeLessThanOrEqual(1152);
        expect(p48.searchRadius).toBe(192);
        expect(p48.corrStep).toBe(4);

        const p96 = computeWsolaParams(96000);
        expect(p96.windowSize).toBe(p96.hopSize * 2);
        expect(p96.windowSize).toBeGreaterThan(p48.windowSize);
        expect(p96.searchRadius).toBeGreaterThan(p48.searchRadius);
        expect(p96.corrStep).toBeGreaterThan(p48.corrStep);
    });

    it('clamps parameters at very low and very high sample rates', () => {
        const low = computeWsolaParams(8000);
        expect(low.hopSize).toBe(256);
        expect(low.windowSize).toBe(512);
        expect(low.searchRadius).toBe(64);
        expect(low.corrStep).toBe(1);

        const high = computeWsolaParams(384000);
        expect(high.hopSize).toBe(2048);
        expect(high.windowSize).toBe(4096);
        expect(high.searchRadius).toBe(512);
        expect(high.corrStep).toBeGreaterThanOrEqual(16);
    });
});

describe('WsolaTimeStretcher', () => {
    it('preserves pitch and stretches duration proportionally across playback rates', () => {
        const sampleRate = 48000;
        const freqHz = 220;
        const input = makeSineWave(sampleRate, freqHz, 2.0);

        for (const rate of [0.5, 1.5, 2.0, 4.0]) {
            const stretcher = new WsolaTimeStretcher(sampleRate, rate);
            stretcher.pushInput(input, 0);

            const chunks: Float32Array[] = [];
            const block = new Float32Array(128);
            while (true) {
                const written = stretcher.pullOutput(block, 1);
                if (written === 0) break;
                chunks.push(block.slice(0, written));
            }

            const totalSamples = chunks.reduce((sum, c) => sum + c.length, 0);
            const expectedSamples = input.length / rate;
            // Allow ~2 windows of tail margin since synthesis stops when < 1 window remains
            expect(Math.abs(totalSamples - expectedSamples)).toBeLessThan(stretcher.windowSize * 2);

            const merged = new Float32Array(totalSamples);
            let offset = 0;
            for (const c of chunks) {
                merged.set(c, offset);
                offset += c.length;
            }

            // Skip brief startup transient and measure pitch on steady-state region
            const steady = merged.subarray(stretcher.hopSize, merged.length - stretcher.hopSize);
            const measuredFreq = estimateFreqHz(steady, sampleRate);
            expect(Math.abs(measuredFreq - freqHz)).toBeLessThan(8);
        }
    });

    it('advances currentTime smoothly on every 128-sample quantum without hop-sized jumps', () => {
        const sampleRate = 48000;
        const rate = 4.0;
        const startTime = 10.0;
        const stretcher = new WsolaTimeStretcher(sampleRate, rate);
        stretcher.pushInput(makeSineWave(sampleRate, 300, 1.0), startTime);

        const block = new Float32Array(128);
        const expectedStep = (128 / sampleRate) * rate;
        const times: number[] = [];

        for (let i = 0; i < 16; i++) {
            const written = stretcher.pullOutput(block, 1);
            expect(written).toBe(128);
            const t = stretcher.currentTime;
            expect(t).toBeDefined();
            times.push(t!);
        }

        // First quantum should report startTime + 1 quantum (not startTime + 1 full hop)
        expect(times[0]).toBeCloseTo(startTime + expectedStep, 5);

        for (let i = 1; i < times.length; i++) {
            expect(times[i] - times[i - 1]).toBeCloseTo(expectedStep, 5);
        }
    });

    it('preserves buffered audio and keeps timestamps monotonic when changing rate mid-playback', () => {
        const sampleRate = 48000;
        const stretcher = new WsolaTimeStretcher(sampleRate, 1.5);
        stretcher.pushInput(makeSineWave(sampleRate, 260, 1.5), 5.0);

        const block = new Float32Array(128);
        let prevTime = 5.0;

        // Play several quanta at 1.5x
        for (let i = 0; i < 6; i++) {
            expect(stretcher.pullOutput(block, 1)).toBe(128);
            const t = stretcher.currentTime!;
            expect(t).toBeGreaterThan(prevTime);
            prevTime = t;
        }

        const bufferedBefore = stretcher.bufferedOutputSamples;
        const inputBefore = stretcher.inputLength;
        expect(bufferedBefore).toBeGreaterThan(0);

        // Switch from 1.5x to 2.5x without resetting
        stretcher.setPlaybackRate(2.5);
        expect(stretcher.bufferedOutputSamples).toBe(bufferedBefore);
        expect(stretcher.inputLength).toBe(inputBefore);

        for (let i = 0; i < 10; i++) {
            expect(stretcher.pullOutput(block, 1)).toBe(128);
            for (const s of block) {
                expect(Number.isFinite(s)).toBe(true);
            }
            const t = stretcher.currentTime!;
            expect(t).toBeGreaterThan(prevTime);
            prevTime = t;
        }
    });

    it('drains remaining unconsumed input cleanly for 1x handoff while keeping residual output', () => {
        const sampleRate = 48000;
        const stretcher = new WsolaTimeStretcher(sampleRate, 2.0);
        const input = makeSineWave(sampleRate, 440, 1.0);
        stretcher.pushInput(input, 2.0);

        const block = new Float32Array(128);
        expect(stretcher.pullOutput(block, 1)).toBe(128);
        const timeAfterOneQuantum = stretcher.currentTime!;
        const remainingOut = stretcher.bufferedOutputSamples;
        expect(remainingOut).toBeGreaterThan(0);

        const residual = stretcher.drainRemainingInput();
        expect(residual).not.toBeNull();
        expect(residual!.samples.length).toBeGreaterThan(0);
        // Residual input should start right where the already-synthesized output ends
        expect(residual!.time).toBeGreaterThan(timeAfterOneQuantum);

        // Remaining synthesized output can still be drained without synthesizing new hops
        const drained = new Float32Array(remainingOut);
        expect(stretcher.pullOutput(drained, 1, undefined, false)).toBe(remainingOut);
        expect(stretcher.bufferedOutputSamples).toBe(0);
        expect(stretcher.currentTime!).toBeCloseTo(residual!.time, 4);
    });
});
