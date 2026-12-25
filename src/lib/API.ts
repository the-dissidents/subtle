import { invoke, Channel } from '@tauri-apps/api/core';
import { Debug } from '@the_dissidents/tauri-debug';
import { BinaryReader } from './details/BinaryReader';
import type { MediaEvent } from './bindings/MediaEvent';
import type { StreamDescription } from './bindings/StreamDescription';
import type { ResolvedFontFamily } from './bindings/ResolvedFontFamily';
import type { SubsetResult } from './bindings/SubsetResult';
import type { BufferHandle, ReadonlyBufferHandle, SlabBuffer } from './details/SlabBuffer';
import type { DiffEntry } from './bindings/DiffEntry';
import type { EntryScorer } from './bindings/EntryScorer';
import type { MatchResult } from './bindings/MatchResult';
import type { EncodeResult } from './bindings/EncodeResult';
import type { OcrRoi } from './bindings/OcrRoi';
import type { OcrAnchor } from './bindings/OcrAnchor';
import type { OcrLanguageInfo } from './bindings/OcrLanguageInfo';
import type { OcrSourceConfig } from './bindings/OcrSourceConfig';
import type { OcrTaskConfig } from './bindings/OcrTaskConfig';
import type { OcrEvent } from './bindings/OcrEvent';
import type { OcrRect } from './bindings/OcrRect';
import type { OcrCue } from './bindings/OcrCue';

export type {
    OcrRoi, OcrAnchor, OcrLanguageInfo, OcrSourceConfig, OcrTaskConfig, OcrEvent, OcrRect, OcrCue
};

export type OcrPreviewFrame = {
    width: number,
    height: number,
    displayWidth: number,
    displayHeight: number,
    time: number,
    rgba: Uint8ClampedArray<ArrayBuffer>,
};

export type OcrDebugCropFrame = {
    width: number,
    height: number,
    sourceWidth: number,
    sourceHeight: number,
    time: number,
    anchorIndex: number,
    rgba: Uint8ClampedArray<ArrayBuffer>,
};

export type OcrDebugRecognizedLine = {
    width: number,
    height: number,
    sourceWidth: number,
    sourceHeight: number,
    confidence: number,
    detectionConfidence: number,
    text: string,
    rgba: Uint8ClampedArray<ArrayBuffer>,
};

export type OcrDebugRecognizerCrops = {
    time: number,
    anchorIndex: number,
    lines: OcrDebugRecognizedLine[],
};

export class MediaError extends Error {
    constructor(msg: string, public readonly from: string) {
        super(`${msg} (${from})`);
        this.name = 'MediaError';
    }
}

type MediaEventKey = MediaEvent['event'];
type MediaEventData = {[E in MediaEvent as E['event']]: E['data']};
type MediaEventHandler<key extends MediaEventKey> = (data: MediaEventData[key]) => void;

export type VideoStatus = MediaEventData['videoStatus'];
export type AudioStatus = MediaEventData['audioStatus'];
export type AudioSampleDelta = {
    startIndex: number,
    startTime: number,
    endTime: number,
    intensity: ArrayLike<number>
};
export type VideoSampleDelta = {
    keyframes: Array<[number, number]>,
    startTime: number,
    endTime: number
};
export type SampleResult = {
    audio: AudioSampleDelta | null,
    video: VideoSampleDelta | null,
    isEof: boolean
};
export type BackendSubtitleData = MediaEventData['subtitleData'];

function createChannel(
    from: string, handler: {[key in MediaEventKey]?: MediaEventHandler<key>},
    reject: (e: unknown) => void, timeout = 2000
) {
    if (timeout > 0) setTimeout(
        () => reject(new MediaError(`timed out [${timeout}ms]`, from)), timeout);

    const channel = new Channel<MediaEvent>;
    channel.onmessage = (msg) => {
        const h = handler[msg.event];
        if (h) {
            h(msg.data as never);
            return;
        }

        switch (msg.event) {
        case 'debug':
            void Debug.info(msg.data.message);
            break;
        case 'runtimeError':
            return reject(new MediaError('runtimeError: ' + msg.data.what, from));
        case 'invalidId':
            return reject(new MediaError('invalid media ID referenced', from));
        default:
            return reject(new Error('unhandled event: ' + msg.event));
        }
    }
    // Debug.trace('created channel for', from);
    return channel;
}

export type VideoFrameData = {
    readonly pktpos: number,
    readonly time: number,
    readonly stride: number,
    readonly length: number,
    readonly size: readonly [width: number, height: number],
    readonly content: BufferHandle<ImageDataArray>
};

export type ReadonlyVideoFrameData = {
    readonly pktpos: number,
    readonly time: number,
    readonly stride: number,
    readonly length: number,
    readonly size: readonly [width: number, height: number],
    readonly content: ReadonlyBufferHandle<ImageDataArray>
};

export type AudioFrameData = {
    pktpos: number,
    time: number,
    length: number,
    content: Float32Array
};

export type DecodeResult = {
    video: VideoFrameData[],
    audio: AudioFrameData[],
    readTime: number
}

export class MMedia {
    #destroyed = false;
    #currentJobs = 0;
    #video: VideoStatus | undefined;
    #audio: AudioStatus | undefined;
    #outSize: [number, number] = [-1, -1];
    #eof = false;

    get video(): Readonly<VideoStatus> | undefined {
        return this.#video;
    }

    get audio(): Readonly<AudioStatus> | undefined {
        return this.#audio;
    }

    get outputSize(): readonly [number, number] {
        return this.#outSize;
    }

    get streams(): readonly StreamDescription[] {
        return this._streams;
    }

    get duration() {
        return this._duration;
    }

    get hasJob() {
        Debug.assert(this.#currentJobs >= 0);
        return this.#currentJobs != 0;
    }

    get isEOF() {
        return this.#eof;
    }

    private constructor(
        private id: number,
        private _duration: number,
        private _streams: StreamDescription[]
    ) {
        void Debug.info(`media ${id} opened`);
    }

    #readFrames(
        data: ArrayBuffer,
        pool: SlabBuffer<ImageDataArray>
    ): DecodeResult {
        const start = performance.now();

        const view = new BinaryReader(data);
        const nA = view.readU32();
        const audio: AudioFrameData[] = [];
        for (let i = 0; i < nA; i++)
            audio.push(this.#readAudioFrame(view));

        const nV = view.readU32();
        // Debug.trace(`readFrames: ${nV} video frames in the pack`);
        const video: VideoFrameData[] = [];
        for (let i = 0; i < nV; i++)
            video.push(this.#readVideoFrame(view, pool));

        return { audio, video, readTime: performance.now() - start };
    }

    #readAudioFrame(view: BinaryReader<ArrayBuffer>): AudioFrameData {
        const time = view.readF64();
        const pktpos = view.readI64();
        const length = view.readU32();
        const content = view.readF32Array(length, { copy: true });
        return { pktpos, time, length, content };
    }

    #readVideoFrame(
        view: BinaryReader<ArrayBuffer>,
        pool: SlabBuffer<ImageDataArray>
    ): VideoFrameData {
        const time = view.readF64();
        const pktpos = view.readI64();
        const stride = view.readU32();
        const length = view.readU32();
        const content = view.readU8ClampedArray(length, { copy: true });
        const buf = pool.allocate(length);
        buf.data.set(content);
        return { pktpos, time, stride, length, content: buf, size: [...this.#outSize] };
    }

    static async open(path: string) {
        const id = await new Promise<number>((resolve, reject) => {
            const channel = createChannel('open', {
                opened: (data) => resolve(data.id)
            }, reject);
            void invoke('open_media', {path, channel});
        });
        const status = await new Promise<{
            audioIndex: number,
            videoIndex: number,
            duration: number,
            streams: StreamDescription[]
        }>((resolve, reject) => {
            const channel = createChannel('open/status', {
                mediaStatus: (data) => resolve(data)
            }, reject);
            void invoke('media_status', {id, channel});
        });
        return new MMedia(id, status.duration, status.streams);
    }

    get isClosed() {
        return this.#destroyed;
    }

    async close() {
        Debug.assert(!this.#destroyed);
        await new Promise<void>((resolve, reject) => {
            const channel = createChannel('close', {
                done: () => {
                    void Debug.info(`media ${this.id} closed`);
                    this.#destroyed = true;
                    // IPC.deleteListeners(this);
                    resolve();
                }
            }, reject);
            void invoke('close_media', {id: this.id, channel});
        });
    }

    async openAudio(audioId: number) {
        Debug.assert(!this.#destroyed);
        this.#audio = await new Promise<AudioStatus>((resolve, reject) => {
            const channel = createChannel('openAudio', {
                audioStatus: (data) => resolve(data)
            }, reject);
            void invoke('open_audio', {id: this.id, audioId, channel});
        });
        return this.#audio;
    }

    async openAudioSampler(audioId: number, samplePerSecond: number) {
        Debug.assert(!this.#destroyed);
        this.#audio = await new Promise<AudioStatus>((resolve, reject) => {
            const channel = createChannel('openAudioSampler', {
                audioStatus: (data) => resolve(data)
            }, reject);
            void invoke('open_audio_sampler', {id: this.id, audioId, samplePerSecond, channel});
        });
        return this.#audio;
    }

    async openVideo(videoId: number, accel: boolean) {
        Debug.assert(!this.#destroyed);
        this.#video = await new Promise<VideoStatus>((resolve, reject) => {
            const channel = createChannel('openVideo', {
                videoStatus: (data) => resolve(data)
            }, reject);
            void invoke('open_video', {id: this.id, videoId, accel, channel});
        });
        this.#outSize = [...this.#video.size];
        return this.#video;
    }

    async openVideoSampler(videoId: number, accel: boolean) {
        Debug.assert(!this.#destroyed);
        this.#video = await new Promise<VideoStatus>((resolve, reject) => {
            const channel = createChannel('openVideoSampler', {
                videoStatus: (data) => resolve(data)
            }, reject);
            void invoke('open_video_sampler', {id: this.id, videoId, accel, channel});
        });
        return this.#video;
    }

    async extractSubtitles(subId: number) {
        Debug.assert(!this.#destroyed);
        return await new Promise<BackendSubtitleData>((resolve, reject) => {
            const channel = createChannel('extractSubtitles', {
                subtitleData: (data) => resolve(data),
                progress: (data) => void Debug.info('progress: ', data.value),
            }, reject, -1);
            void invoke('extract_subtitles', {id: this.id, subId, channel});
        });
    }

    async setVideoSize(width: number, height: number) {
        Debug.assert(!this.#destroyed);
        Debug.assert(this.#video !== undefined);
        width = Math.max(1, Math.round(width));
        height = Math.max(1, Math.round(height));
        await new Promise<void>((resolve, reject) => {
            const channel = createChannel('setVideoSize', {
                done: () => resolve()
            }, reject);
            void invoke('video_set_size', {id: this.id, channel, width, height});
        });
        this.#outSize = [width, height];
    }

    #readSampleResult(data: ArrayBuffer): SampleResult {
        const view = new BinaryReader(data);
        const flags = view.readU32();

        const hasAudio = (flags & 1) !== 0;
        const hasVideo = (flags & 2) !== 0;
        const isEof = (flags & 4) !== 0;

        let audio: AudioSampleDelta | null = null;
        if (hasAudio) {
            const startIndex = view.readU32();
            const length = view.readU32();
            const startTime = view.readF64();
            const endTime = view.readF64();
            const intensity = view.readF32Array(length, { copy: false });
            audio = { startIndex, startTime, endTime, intensity };
        }

        let video: VideoSampleDelta | null = null;
        if (hasVideo) {
            const startTime = view.readF64();
            const endTime = view.readF64();
            const kfCount = view.readU32();
            view.readU32();
            const keyframes: Array<[number, number]> = new Array(kfCount);
            for (let i = 0; i < kfCount; i++) {
                const time = view.readF64();
                const pos = view.readI64();
                keyframes[i] = [time, pos];
            }
            video = { keyframes, startTime, endTime };
        }

        return { audio, video, isEof };
    }

    async sampleAutomatic(targetWorkingTimeMs: number): Promise<SampleResult> {
        Debug.assert(!this.#destroyed);
        Debug.assert(this.#currentJobs == 0);
        this.#currentJobs += 1;
        try {
            let channelError: string | undefined;
            const channel = new Channel<MediaEvent>();
            channel.onmessage = (msg) => {
                if (msg.event === 'debug')
                    void Debug.info(msg.data.message);
                else if (msg.event === 'runtimeError')
                    channelError = 'runtimeError: ' + msg.data.what;
                else if (msg.event === 'invalidId')
                    channelError = 'invalid media ID referenced';
            };
            try {
                const buf = await invoke<ArrayBuffer>('sample_automatic', {
                    id: this.id, targetWorkingTimeMs, channel
                });
                return this.#readSampleResult(buf);
            } catch (err) {
                if (channelError)
                    throw new MediaError(channelError, 'sampleAutomatic');
                throw err;
            }
        } finally {
            this.#currentJobs -= 1;
        }
    }

    async decodeAutomatic(
        targetWorkingTimeMs: number,
        pool: SlabBuffer<ImageDataArray>
    ) {
        Debug.assert(!this.#destroyed);
        Debug.assert(this.#currentJobs == 0);
        this.#currentJobs += 1;
        try {
            const channel = new Channel<MediaEvent>();
            channel.onmessage = (msg) => {
                if (msg.event === 'debug')
                    void Debug.info(msg.data.message);
            };
            const result = await invoke<ArrayBuffer>('get_frames_automatic', {
                id: this.id, targetWorkingTimeMs, channel
            });
            return this.#readFrames(result, pool);
        } finally {
            this.#currentJobs -= 1;
        }
    }

    async seek(time: number) {
        Debug.assert(!this.#destroyed);
        Debug.assert(this.#currentJobs == 0);
        let channel: Channel<MediaEvent> | undefined;
        this.#currentJobs += 1;
        try {
            return await new Promise<void>((resolve, reject) => {
                channel = createChannel('seek', {
                    done: () => resolve()
                }, reject);
                void invoke('seek_media', { id: this.id, channel, time });
            });
        } finally {
            this.#currentJobs -= 1;
        }
    }

    async seekByte(pos: number) {
        Debug.assert(!this.#destroyed);
        Debug.assert(this.#currentJobs == 0);
        let channel: Channel<MediaEvent> | undefined;
        this.#currentJobs += 1;
        try {
            return await new Promise<void>((resolve, reject) => {
                channel = createChannel('seekByte', {
                    done: () => resolve()
                }, reject);
                void invoke('seek_media_byte', { id: this.id, channel, pos });
            });
        } finally {
            this.#currentJobs -= 1;
        }
    }

    async seekAudio(time: number) {
        Debug.assert(!this.#destroyed);
        Debug.assert(this.#currentJobs == 0);
        let channel: Channel<MediaEvent> | undefined;
        this.#currentJobs += 1;
        try {
            return await new Promise<void>((resolve, reject) => {
                channel = createChannel('seekAudio', {
                    done: () => resolve()
                }, reject);
                void invoke('seek_audio', { id: this.id, channel, time });
            });
        } finally {
            this.#currentJobs -= 1;
        }
    }

    async seekVideo(time: number) {
        Debug.assert(!this.#destroyed);
        Debug.assert(this.#currentJobs == 0);
        let channel: Channel<MediaEvent> | undefined;
        this.#currentJobs += 1;
        try {
            return await new Promise<void>((resolve, reject) => {
                channel = createChannel('seekVideo', {
                    done: () => resolve()
                }, reject);
                void invoke('seek_video', { id: this.id, channel, time });
            });
        } finally {
            this.#currentJobs -= 1;
        }
    }

    async skipUntil(time: number, pool: SlabBuffer<ImageDataArray>) {
        Debug.assert(!this.#destroyed);
        Debug.assert(this.#currentJobs == 0);
        this.#currentJobs += 1;
        try {
            const channel = new Channel<MediaEvent>();
            channel.onmessage = (msg) => {
                if (msg.event === 'debug')
                    void Debug.info(msg.data.message);
            };
            const result = await invoke<ArrayBuffer>('skip_until', {
                id: this.id, time, channel
            });
            if (result.byteLength > 0)
                return this.#readFrames(result, pool);
            return { audio: [], video: [], readTime: 0 };
        } finally {
            this.#currentJobs -= 1;
        }
    }

    async getKeyframeBefore(time: number) {
        Debug.assert(!this.#destroyed);
        let channel: Channel<MediaEvent> | undefined;
        return await new Promise<MediaEventData['frameQueryResult'] | null>((resolve, reject) => {
            channel = createChannel('getKeyframeBefore', {
                frameQueryResult: (data) => resolve(data),
                noResult: () => resolve(null)
            }, reject);
            void invoke('get_keyframe_before', { id: this.id, channel, time });
        });
    }

    async getFrameBefore(time: number) {
        Debug.assert(!this.#destroyed);
        let channel: Channel<MediaEvent> | undefined;
        return await new Promise<MediaEventData['frameQueryResult'] | null>((resolve, reject) => {
            channel = createChannel('getKeyframeBefore', {
                frameQueryResult: (data) => resolve(data),
                noResult: () => resolve(null)
            }, reject);
            void invoke('get_frame_before', { id: this.id, channel, time });
        });
    }
}

export const MAPI = {
    async version() {
        return await new Promise<string>((resolve, reject) => {
            const channel = createChannel('version', {
                ffmpegVersion: (data) => resolve(data.value)
            }, reject);
            void invoke('media_version', {channel});
        });
    },

    async config() {
        return await invoke<string>('media_config', {});
    },

    async testPerformance(path: string, postprocess: boolean, hwaccel: boolean) {
        return await new Promise<void>((resolve, reject) => {
            const channel = createChannel('test_performance', {
                done: () => resolve()
            }, reject, -1);
            void invoke('test_performance', {path, postprocess, hwaccel, channel});
        });
    },

    async decodeFile(path: string, encoding: string | null) {
        const { type, data } = await invoke<{ type: 'ok' | 'error', data: string }>(
            'decode_file_as', { path, encoding });
        if (type == 'error') throw new Error(`decode_file_as: ${data}`);
        return data;
    },

    async detectOrDecodeFile(path: string) {
        const result = await invoke<{
            type: 'normal' | 'error', data: string
        } | { type: 'strange' }>(
            'decode_or_detect_file', { path });
        if (result.type == 'error') throw new Error(`decode_or_detect_file: ${result.data}`);
        if (result.type == 'strange') return null;
        return result.data;
    },

    async readSubz(path: string) {
        return await invoke<string>('read_subz', { path });
    },

    async writeSubz(path: string, data: string) {
        await invoke<void>('write_subz', { path, data });
    },

    /** Returns the encodable code points, or `null` if the encoding supports all Unicode. */
    async encodableCodepoints(encoding: string) {
        return await invoke<number[] | null>('encodable_codepoints', { encoding });
    },

    async checkTextEncoding(text: string, encoding: string) {
        return await invoke<EncodeResult>('check_text_encoding', { text, encoding });
    },

    async writeFileEncoded(path: string, text: string, encoding: string) {
        return await invoke<EncodeResult>('write_file_encoded', { path, text, encoding });
    },

    async takePendingFiles() {
        return await invoke<string[]>('take_pending_files');
    },

    async openDevtools() {
        await invoke<void>('open_devtools');
    },

    async getWebviewVersion() {
        return await invoke<string>('get_webview_version');
    },

    async pushHistory(data: string) {
        await invoke<void>('push_history', { data });
    },

    async clearHistory(data: string) {
        await invoke<void>('clear_history', { data });
    },

    async readUndo() {
        return await invoke<string>('read_undo');
    },

    async readRedo() {
        return await invoke<string>('read_redo');
    },

    async resolveFontFamily(name: string) {
        return await invoke<ResolvedFontFamily | null>('resolve_family', { name });
    },

    async getAllFontFamilies() {
        return await invoke<string[]>('get_all_font_families', {});
    },

    async subsetEncode(path: string, index: number, text: string) {
        return await invoke<SubsetResult>('subset_encode', { path, index, text });
    },

    async matchEntries(
        a: DiffEntry[], b: DiffEntry[],
        scorer: EntryScorer, report: (p: number, total: number) => void
    ) {
        const channel = new Channel<[number, number]>(([p, t]) => report(p, t));
        return await invoke<MatchResult | null>('diff_entries', { a, b, scorer, channel });
    },

    async ocrGetLanguages() {
        return await invoke<OcrLanguageInfo[]>('ocr_get_languages');
    },

    async ocrDetectAnchors(
        path: string, videoId: number, language: string,
        startTime: number | null = null, endTime: number | null = null,
        onEvent?: (ev: OcrEvent) => void
    ) {
        const channel = new Channel<OcrEvent>((ev) => onEvent?.(ev));
        return await invoke<OcrAnchor[]>('ocr_detect_anchors', {
            path, videoId, language, startTime, endTime, channel
        });
    },

    async ocrGrabPreviewFrame(
        path: string, videoId: number, time: number, maxWidth = 960
    ): Promise<OcrPreviewFrame> {
        const buf = await invoke<ArrayBuffer>('ocr_grab_preview_frame', {
            path, videoId, time, maxWidth
        });
        const view = new BinaryReader(buf);
        const width = view.readU32();
        const height = view.readU32();
        const displayWidth = view.readU32();
        const displayHeight = view.readU32();
        const actualTime = view.readF64();
        const rgba = view.readU8ClampedArray(width * height * 4, { copy: true });
        return { width, height, displayWidth, displayHeight, time: actualTime, rgba };
    },

    async ocrStartTask(
        config: OcrTaskConfig,
        onEvent: (ev: OcrEvent) => void
    ) {
        const channel = new Channel<OcrEvent>((ev) => onEvent(ev));
        await invoke<void>('ocr_start_task', { config, channel });
    },

    async ocrCancelTask(taskId: number) {
        return await invoke<boolean>('ocr_cancel_task', { taskId });
    },

    async ocrSetTaskPaused(taskId: number, paused: boolean) {
        return await invoke<boolean>('ocr_set_task_paused', { taskId, paused });
    },

    async ocrGrabDebugCrop(taskId: number): Promise<OcrDebugCropFrame> {
        const buf = await invoke<ArrayBuffer>('ocr_grab_debug_crop', { taskId });
        const view = new BinaryReader(buf);
        const width = view.readU32();
        const height = view.readU32();
        const sourceWidth = view.readU32();
        const sourceHeight = view.readU32();
        const time = view.readF64();
        const anchorIndex = view.readU32();
        const rgba = view.readU8ClampedArray(width * height * 4, { copy: true });
        return { width, height, sourceWidth, sourceHeight, time, anchorIndex, rgba };
    },

    async ocrGrabDebugRecognizerCrops(taskId: number): Promise<OcrDebugRecognizerCrops> {
        const buf = await invoke<ArrayBuffer>('ocr_grab_debug_recognizer_crops', { taskId });
        const view = new BinaryReader(buf);
        const time = view.readF64();
        const anchorIndex = view.readU32();
        const count = view.readU32();
        const lines: OcrDebugRecognizedLine[] = [];
        for (let i = 0; i < count; i++) {
            const width = view.readU32();
            const height = view.readU32();
            const sourceWidth = view.readU32();
            const sourceHeight = view.readU32();
            const confidence = view.readF64();
            const detectionConfidence = view.readF64();
            const text = view.readString();
            const rgba = view.readU8ClampedArray(width * height * 4, { copy: true });
            lines.push({
                width, height, sourceWidth, sourceHeight, confidence,
                detectionConfidence, text, rgba,
            });
        }
        return { time, anchorIndex, lines };
    }
};
