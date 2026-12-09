import { describe, expect, test, vi } from 'vitest';
import type { SampleResult } from '../lib/API';
import { MediaSampler } from '../lib/component/timeline/MediaSampler';

// The sampler only needs this for opening hardware-accelerated decoders, which
// isn't exercised here; importing the real config would pull in browser APIs.
vi.mock('../lib/config/Groups', () => ({
    InterfaceConfig: { data: { useHwaccel: false } },
}));

// The real logger forwards everything to Tauri, which isn't available here.
vi.mock('../lib/Debug', () => ({
    Debug: {
        assert(cond: boolean, ...rest: unknown[]) {
            if (!cond) throw new Error('assertion failed ' + rest.join(' '));
        },
        early() { /* noop */ },
        never(value: never): never { throw new Error('unreachable: ' + String(value)); },
        trace: async () => { /* noop */ },
        debug: async () => { /* noop */ },
        info: async () => { /* noop */ },
        warn: async () => { /* noop */ },
        error: async () => { /* noop */ },
    },
}));

const RESOLUTION = 100;

/**
 * A stand-in for `MMedia` that behaves like the backend sampler: it decodes
 * forward in fixed steps from wherever it was last asked to seek to.
 */
class FakeMedia {
    closed = false;
    duration = 30;
    audio = { index: 0, startTime: 0, length: 30 * 48000, sampleRate: 48000 };
    video = { framerate: 30 };

    seeks: number[] = [];
    calls = 0;
    /** Where the decoder currently is. */
    pos = 0;
    step = 1;
    /** Optional behavior override: throw on these call numbers. */
    failOn = new Set<number>();
    /** When true, the backend successfully returns but produces no data at all. */
    silent = false;

    get isClosed() { return this.closed; }

    seekVideo(time: number) {
        if (this.closed) throw new Error('closed');
        this.seeks.push(time);
        // a seek lands on the previous keyframe
        this.pos = Math.max(0, time - 0.5);
    }

    sampleAutomatic(_targetWorkingTimeMs: number): SampleResult {
        this.calls += 1;
        if (this.closed) throw new Error('closed');
        if (this.failOn.has(this.calls)) throw new Error('synthetic failure');
        if (this.silent)
            return { audio: null, video: null, isEof: false };

        const start = this.pos;
        const end = start + this.step;
        this.pos = end;
        return {
            audio: {
                startIndex: Math.round(start * RESOLUTION),
                startTime: start,
                endTime: end,
                intensity: new Array<number>(Math.round(this.step * RESOLUTION)).fill(0.5),
            },
            video: null,
            isEof: end >= this.duration,
        };
    }

    close() { this.closed = true; }
}

function make(media: FakeMedia) {
    return new (MediaSampler as unknown as new (
        media: FakeMedia, resolution: number) => MediaSampler)(media, RESOLUTION);
}

function isSampled(sampler: MediaSampler, time: number) {
    const value = sampler.intensityData(1,
        Math.round(time * RESOLUTION), Math.round(time * RESOLUTION) + 1)[0];
    return !isNaN(value);
}

describe('MediaSampler', () => {
    test('samples the requested range and then stops', async () => {
        const media = new FakeMedia();
        const sampler = make(media);
        let progressEvents = 0;
        sampler.onProgress = () => progressEvents += 1;

        await sampler.startSampling(0, 10);

        expect(sampler.isSampling).toBe(false);
        expect(sampler.sampleProgress).toBeGreaterThanOrEqual(10);
        expect(isSampled(sampler, 0)).toBe(true);
        expect(isSampled(sampler, 9)).toBe(true);
        expect(progressEvents).toBeGreaterThan(0);
    });

    test('cancelling before the first batch does not leave it busy forever', async () => {
        const media = new FakeMedia();
        const sampler = make(media);

        const sampling = sampler.startSampling(0, 10);
        expect(sampler.isSampling).toBe(true);
        sampler.tryCancelSampling();
        await sampling;

        expect(sampler.isSampling).toBe(false);
        // and it can sample again afterwards
        await sampler.startSampling(0, 10);
        expect(sampler.isSampling).toBe(false);
        expect(sampler.sampleProgress).toBeGreaterThanOrEqual(10);
    });

    test('seeks back when the decoder is already past the requested region', async () => {
        const media = new FakeMedia();
        const sampler = make(media);

        await sampler.startSampling(0, 10);
        expect(media.seeks).toEqual([0]);

        // Sampled data now ends around 10, but ask for an earlier gap.
        // Continuing without a seek would write the data at the wrong place.
        await sampler.startSampling(1, 2);
        expect(media.seeks).toEqual([0, 1]);
        expect(isSampled(sampler, 1)).toBe(true);
    });

    test('does not keep hammering a region that cannot be filled', async () => {
        const media = new FakeMedia();
        media.silent = true;
        const sampler = make(media);

        await sampler.startSampling(0, 10);
        expect(sampler.isSampling).toBe(false);
        const callsAfterFirstAttempt = media.calls;
        expect(callsAfterFirstAttempt).toBeGreaterThan(0);

        // The render loop would immediately ask for the same gap again.
        await sampler.startSampling(0, 10);
        expect(media.calls).toBe(callsAfterFirstAttempt);
        expect(sampler.isSampling).toBe(false);
    });

    test('retries a failed backend call, then gives up', async () => {
        const media = new FakeMedia();
        media.failOn = new Set([1, 2, 3]);
        const sampler = make(media);

        await sampler.startSampling(0, 10);

        expect(sampler.isSampling).toBe(false);
        expect(media.calls).toBe(3);
    });

    test('tracks retry cooldowns independently per region and exposes isRegionThrottled', async () => {
        const media = new FakeMedia();
        media.silent = true;
        const sampler = make(media);

        await sampler.startSampling(1, 2);
        expect(sampler.isRegionThrottled(1)).toBe(true);
        expect(sampler.isRegionThrottled(15)).toBe(false);

        // A second unfillable region should not evict the first region's cooldown
        await sampler.startSampling(15, 16);
        expect(sampler.isRegionThrottled(1)).toBe(true);
        expect(sampler.isRegionThrottled(15)).toBe(true);

        // A third unthrottled region can still be sampled once data becomes available
        media.silent = false;
        await sampler.startSampling(20, 25);
        expect(isSampled(sampler, 20)).toBe(true);
        expect(sampler.isRegionThrottled(20)).toBe(false);
    });
});
