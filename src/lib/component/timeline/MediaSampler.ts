import { OrderedMap } from "@js-sdsl/ordered-map";
import { MMedia, type SampleResult } from "../../API";
import { InterfaceConfig } from "../../config/Groups";
import { Debug } from "@the_dissidents/tauri-debug";
import { AggregationTree } from "../../details/AggregationTree";
import { Mutex } from "../../details/Mutex";

/** Time allotted to each backend sampling call, in milliseconds. */
const WORK_TIME_MS = 20;

/** Consecutive failed sampling calls tolerated before giving up for a while. */
const MAX_FAILED_CALLS = 3;

/** Consecutive batches without any progress before we try to recover by seeking. */
const MAX_STALLED_BATCHES = 3;

/** How many times a single sampling session may recover by seeking. */
const MAX_RESTARTS = 2;

/** Delay between retries of a failed sampling call, multiplied by the attempt number. */
const RETRY_DELAY_MS = 250;

/**
 * How long we refuse to retry a region that we just failed to fill.
 * Without this, a region that cannot be sampled for whatever reason would be
 * requested again by the render loop immediately, forever. The cooldown grows
 * each time the same region fails again.
 */
const UNFILLABLE_COOLDOWN_MS = 2000;
const MAX_UNFILLABLE_COOLDOWN_MS = 30000;

/** Start positions closer than this are considered "the same region" for retry throttling. */
const SAME_REGION_TOLERANCE = 0.5;

/**
 * If the decoder is this many seconds behind the position we want to sample,
 * seeking there is cheaper than decoding everything in between.
 */
const MAX_CONTINUOUS_DECODE_SECONDS = 10;

/** How long to wait for the next animation frame before sampling anyway. */
const FRAME_TIMEOUT_MS = 100;

/**
 * Wait for the next animation frame, but don't hang if frames are not delivered
 * (for example, when the window is hidden).
 */
function nextFrame() {
    return new Promise<void>((resolve) => {
        let resolved = false;
        const finish = () => {
            if (resolved) return;
            resolved = true;
            clearTimeout(timer);
            resolve();
        };
        const timer = setTimeout(finish, FRAME_TIMEOUT_MS);
        if (typeof requestAnimationFrame === 'function')
            requestAnimationFrame(finish);
        else
            finish();
    });
}

function delay(ms: number) {
    return new Promise<void>((resolve) => setTimeout(resolve, ms));
}

class Index {
    private set = new OrderedMap<number, number>();

    add(t: number, pos: number) {
        this.set.setElement(t, pos);
    }

    /** returns true if there is at least 1 keyframe in [left, right] */
    query(left: number, right: number) {
        const it = this.set.lowerBound(left);
        if (it.equals(this.set.rEnd())) return false;
        return it.pointer[0] <= right;
    }
}

export class MediaSampler {
    #samplerStart = 0;
    #sampleEnd = 0;
    #sampleProgress = 0;
    #cancelling = false;

    #sampling = false;
    #mutex = new Mutex(1000, 'MediaSampler');

    #eofTimestamp = -1;

    /**
     * The media position the backend decoder is known to have reached, or
     * `undefined` if that's unknown and has to be established by seeking.
     */
    #decoderPos: number | undefined;

    /** Range of audio data written by the current sampling session, in seconds. */
    #writtenFrom = Infinity;
    #writtenTo = -Infinity;

    /** Furthest position each stream has reached in the current session, for stall detection. */
    #audioReached = -Infinity;
    #videoReached = -Infinity;

    /** Regions that recently failed to fill, with per-region backoff cooldowns. */
    #throttledRegions: { from: number, retryAt: number, attempts: number }[] = [];

    #intensity: AggregationTree<Float32Array>;
    #videoIndex: Index;

    onProgress?: () => void;

    get startTime() { return this.media.audio!.startTime; }
    get endTime() {
        return this.#eofTimestamp > 0
            ? this.#eofTimestamp
            : this.media.duration + this.startTime;
    }

    get #iota() {
        return 2 / this.resolution;
    }

    #updateEOF(value: number | undefined) {
        if (value !== undefined && (this.#eofTimestamp < 0 || this.#eofTimestamp > value))
            this.#eofTimestamp = value;
    }

    /** points per second */
    get keyframeResolution() { return this.media.video!.framerate; }
    /** points per second */
    get intensityResolution() { return this.resolution; }
    get isSampling() { return this.#sampling; }
    get sampleStart() { return this.#samplerStart; }
    get sampleEnd() { return this.#sampleEnd; }
    get sampleProgress() { return this.#sampleProgress; }

    intensityData(level: number, from: number, to: number) {
        return this.#intensity.getLevel(level).subarray(from, to);
    }

    keyframeData(from: number, to: number) {
        return this.#videoIndex.query(from, to);
    }

    async getKeyframeBefore(time: number) {
        return await this.media.getKeyframeBefore(time);
    }

    async getFrameBefore(time: number) {
        return await this.media.getFrameBefore(time);
    }

    private constructor(
        private readonly media: MMedia,
        /** points per second */
        private readonly resolution: number,
    ) {
        Debug.assert(media.audio !== undefined);
        this.#intensity = new AggregationTree(Float32Array,
            // leave some seconds at the end to account for inaccurate duration
            Math.ceil((this.media.duration + 5) * this.resolution), Math.max);
        this.#videoIndex = new Index();
    }

    static async open(media: MMedia, audio: number, resolution: number) {
        await media.openAudioSampler(audio, resolution);
        await media.openVideoSampler(-1, InterfaceConfig.data.useHwaccel);

        return new MediaSampler(media, resolution);
    }

    async setAudioStream(id: number) {
        if (id == this.media.audio!.index) return;
        if (this.isSampling)
            this.tryCancelSampling();
        await this.#mutex.use(async () => {
            await this.media.openAudioSampler(id, this.resolution);
            this.#intensity.clear();
            // the audio stream may have a different length, so anything we
            // inferred about the end of the media is no longer trustworthy
            this.#eofTimestamp = -1;
            this.#throttledRegions = [];
        });
    }

    async close() {
        if (this.media.isClosed)
            return Debug.early();
        if (this.isSampling)
            this.tryCancelSampling();
        await this.#mutex.use(() => this.media.close());
    }

    tryCancelSampling() {
        Debug.assert(this.#sampling);
        this.#cancelling = true;
    }

    changeSamplingEnd(to: number) {
        Debug.assert(this.#sampling);
        if (this.sampleProgress >= to)
            this.#cancelling = true;
        this.#sampleEnd = to;
    }

    async startSampling(from: number, to: number): Promise<void> {
        Debug.assert(!this.media.isClosed && this.media.audio !== undefined);
        if (this.#sampling) return Debug.early();

        Debug.assert(to > from);
        if (from < this.startTime)
            from = this.startTime;
        if (from >= this.endTime - this.#iota) return;
        if (to > this.endTime)
            to = this.endTime;
        if (from >= to) return;
        // Quiet early return: a visible gap makes the render loop ask for the
        // same region on every frame, so logging here would be very noisy.
        if (this.isRegionThrottled(from)) return;

        this.#sampling = true;
        this.#cancelling = false;
        this.#samplerStart = from;
        this.#sampleProgress = from;
        this.#sampleEnd = to;
        this.#writtenFrom = Infinity;
        this.#writtenTo = -Infinity;
        this.#audioReached = -Infinity;
        this.#videoReached = -Infinity;

        try {
            await this.#runSampling(from);
        } catch (e) {
            await Debug.warn('sampling loop failed:', e);
        } finally {
            const cancelled = this.#cancelling;
            // Always reset the flags. Otherwise a single early return would
            // leave the sampler marked as busy forever, and neither the
            // waveform nor any caller could ever sample again.
            this.#sampling = false;
            this.#cancelling = false;
            // If we stopped without producing data for the region we were asked
            // to fill, don't let the render loop immediately ask for it again.
            if (!cancelled && !this.#sessionCovers(from))
                this.#throttleRetries(from);
            else if (!cancelled)
                this.#clearThrottledRegion(from);
            this.onProgress?.();
        }
    }

    /** Returns true if `time` falls inside a region currently on retry cooldown. */
    isRegionThrottled(time: number): boolean {
        const now = performance.now();
        return this.#throttledRegions.some((r) =>
            now < r.retryAt && Math.abs(time - r.from) < SAME_REGION_TOLERANCE);
    }

    /** Declares `from` as temporarily unfillable, so we don't hammer it. */
    #throttleRetries(from: number) {
        const now = performance.now();
        const existing = this.#throttledRegions.find((r) =>
            Math.abs(from - r.from) < SAME_REGION_TOLERANCE);
        if (existing) {
            existing.attempts += 1;
            existing.from = from;
            existing.retryAt = now + Math.min(
                UNFILLABLE_COOLDOWN_MS * 2 ** (existing.attempts - 1),
                MAX_UNFILLABLE_COOLDOWN_MS);
            return;
        }
        if (this.#throttledRegions.length >= 64) {
            this.#throttledRegions = this.#throttledRegions.filter((r) => now < r.retryAt);
        }
        this.#throttledRegions.push({
            from,
            attempts: 1,
            retryAt: now + UNFILLABLE_COOLDOWN_MS,
        });
    }

    #clearThrottledRegion(from: number) {
        if (this.#throttledRegions.length === 0) return;
        this.#throttledRegions = this.#throttledRegions.filter((r) =>
            Math.abs(from - r.from) >= SAME_REGION_TOLERANCE);
    }

    /** Whether the audio data written during this session covers `time`. */
    #sessionCovers(time: number) {
        const epsilon = 2 / this.resolution;
        return this.#writtenFrom <= time + epsilon
            && this.#writtenTo >= time - epsilon;
    }

    async #runSampling(from: number): Promise<void> {
        if (!await this.#mutex.use(() => this.#prepareSampling(from)))
            return;

        let failures = 0;
        let stalls = 0;
        let restarts = 0;

        while (!this.#cancelling && !this.media.isClosed) {
            const outcome = await this.#mutex.use(() => this.#sampleBatch());

            if (outcome === 'done')
                return;

            if (outcome === 'retry') {
                failures += 1;
                if (failures >= MAX_FAILED_CALLS) {
                    await Debug.warn(`sampling failed ${failures} times in a row, giving up for now`);
                    return;
                }
                // leave the mutex free while we wait, so other operations
                // (like closing the media) can proceed
                await delay(RETRY_DELAY_MS * failures);
                continue;
            }

            failures = 0;

            if (outcome === 'stalled') {
                stalls += 1;
                if (stalls >= MAX_STALLED_BATCHES) {
                    if (restarts >= MAX_RESTARTS) {
                        await Debug.warn('sampling stalled repeatedly, giving up for now');
                        return;
                    }
                    restarts += 1;
                    stalls = 0;
                    await Debug.warn(`sampling stalled, restarting from ${from.toFixed(4)}`);
                    // force a seek: the decoder may have gotten into a state
                    // where it can no longer produce anything
                    this.#decoderPos = undefined;
                    if (!await this.#mutex.use(() => this.#prepareSampling(from)))
                        return;
                }
            } else {
                stalls = 0;
            }

            await nextFrame();
        }
    }

    /**
     * Make sure the backend decoder is at a position from which sampling will
     * actually produce data for `target`. Returns `false` if we got cancelled.
     */
    async #prepareSampling(target: number): Promise<boolean> {
        if (this.#cancelling || this.media.isClosed) return false;

        const pos = this.#decoderPos;
        // Gaps smaller than this aren't even detected by the caller, so it's
        // not worth seeking back for them.
        const tolerance = 2 / this.resolution;
        const needsSeek = pos === undefined
            // The decoder is already past the region we want to fill. If we
            // just continued, the region would stay empty and its gap would be
            // requested over and over again.
            || pos > target + tolerance
            // Decoding everything in between would be much slower than seeking.
            || target - pos > MAX_CONTINUOUS_DECODE_SECONDS;

        if (needsSeek) {
            await Debug.trace(`sampling: seeking to ${target.toFixed(4)}`);
            await this.#seekTo(target);
            // We land on a keyframe at or before `target`, which is only known
            // after the first batch.
            this.#decoderPos = undefined;
            this.#audioReached = -Infinity;
            this.#videoReached = -Infinity;
        } else {
            await Debug.trace(`sampling: continuing at ${pos?.toFixed(4)} for ${target.toFixed(4)}`);
        }
        return true;
    }

    async #seekTo(target: number) {
        if (this.media.video !== undefined) {
            try {
                await this.media.seekVideo(target);
                return;
            } catch (e) {
                await Debug.warn('sampling: seeking video failed, falling back:', e);
            }
        }
        if (this.media.audio !== undefined) {
            try {
                await this.media.seekAudio(target);
                return;
            } catch (e) {
                await Debug.warn('sampling: seeking audio failed:', e);
            }
        }
        await this.media.seek(target);
    }

    /** Run a single backend sampling call. Must be called while holding the mutex. */
    async #sampleBatch(): Promise<'done' | 'progress' | 'stalled' | 'retry'> {
        if (this.#cancelling || this.media.isClosed) return 'done';

        let result: SampleResult;
        try {
            result = await this.media.sampleAutomatic(WORK_TIME_MS);
        } catch (e) {
            if (this.#cancelling || this.media.isClosed) return 'done';
            await Debug.warn('sampling call failed, will retry:', e);
            return 'retry';
        }

        const previousAudio = this.#audioReached;
        const previousVideo = this.#videoReached;

        if (result.audio) {
            const start = result.audio.startIndex / this.resolution + this.startTime;
            this.#writtenFrom = Math.min(this.#writtenFrom, start);
            this.#writtenTo = Math.max(this.#writtenTo, result.audio.endTime);
            this.#sampleProgress = Math.max(this.#sampleProgress, result.audio.endTime);
            this.#audioReached = Math.max(this.#audioReached, result.audio.endTime);
            this.#intensity.set(result.audio.intensity, result.audio.startIndex);
        }
        if (result.video) {
            for (const [time, pos] of result.video.keyframes)
                this.#videoIndex.add(time, pos);
            this.#videoReached = Math.max(this.#videoReached, result.video.endTime);
        }

        const progressed =
            this.#audioReached > previousAudio
            || this.#videoReached > previousVideo;
        const reached = Math.max(this.#audioReached, this.#videoReached);
        if (reached > (this.#decoderPos ?? -Infinity))
            this.#decoderPos = reached;

        this.onProgress?.();

        if (result.isEof) {
            await Debug.trace(`sampling done upon EOF`,
                result.audio?.endTime?.toFixed(4), result.video?.endTime?.toFixed(4));
            this.#updateEOF(result.audio?.endTime);
            this.#updateEOF(result.video?.endTime);
            return 'done';
        }
        if (this.#sampleProgress > this.#sampleEnd) {
            await Debug.trace(`sampling done: ${this.#samplerStart.toFixed(4)} - ${this.#sampleProgress.toFixed(4)}`);
            return 'done';
        }
        if (this.#cancelling) {
            await Debug.trace('sampling cancelled');
            return 'done';
        }
        if (!progressed)
            return 'stalled';
        return 'progress';
    }
}
