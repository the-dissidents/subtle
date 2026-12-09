import type { AudioFrameData } from "../../../API";
import { WsolaTimeStretcher } from "../../../details/Wsola";

export type AudioInputData = {
    type: 'clearBuffer' | 'suspend' | 'play' | 'query'
} | {
    type: 'shiftUntil',
    time: number
} | {
    type: 'frame',
    frame: AudioFrameData
} | {
    type: 'setVolume',
    value: number
} | {
    type: 'setPlaybackRate',
    value: number
};

export type AudioFeedbackData = {
    type: 'ok' | 'playing',
    isPlaying: boolean,
    bufferLength: number,
    bufferSize: number,
    frameLength: number | undefined,
    time: number | undefined,
    headTime: number | undefined,
    tailTime: number | undefined
};

class DecodedAudioLoader extends AudioWorkletProcessor {
    #time?: number;
    #lastReportTime?: number;
    #buffer: AudioFrameData[] = [];
    #currentPosition = 0;
    #volume = 1;
    #playbackRate = 1;
    #playing: boolean = false;
    #stretcher: WsolaTimeStretcher;

    #updateTime(playing = true) {
        if (this.#playbackRate !== 1 || this.#stretcher.bufferedOutputSamples > 0) {
            this.#time = this.#stretcher.currentTime ?? (
                this.#buffer.length == 0
                    ? undefined
                    : this.#currentPosition / sampleRate + this.#buffer[0].time
            );
        } else {
            this.#time = this.#buffer.length == 0
                ? undefined
                : this.#currentPosition / sampleRate + this.#buffer[0].time;
        }
        if (playing && this.#time !== undefined
            && (this.#lastReportTime === undefined || Math.abs(this.#time - this.#lastReportTime) > 0.003))
        {
            this.#lastReportTime = this.#time;
            this.#postFeedback('playing');
        }
    }

    constructor(options?: AudioWorkletNodeOptions) {
        super(options);
        this.#stretcher = new WsolaTimeStretcher(sampleRate, this.#playbackRate);

        this.port.onmessage = (e: MessageEvent<AudioInputData>) => {
            switch (e.data.type) {
                case "query":
                    this.#postFeedback('ok');
                    break;
                case "suspend":
                    this.#playing = false;
                    this.#postFeedback('ok');
                    break;
                case "play":
                    this.#playing = true;
                    this.#postFeedback('ok');
                    break;
                case "clearBuffer":
                    this.#buffer = [];
                    this.#currentPosition = 0;
                    this.#stretcher.reset();
                    this.#updateTime(false);
                    this.#postFeedback('ok');
                    break;
                case "frame":
                    this.#buffer.push(e.data.frame);
                    this.#updateTime(false);
                    this.#postFeedback('ok');
                    break;
                case "shiftUntil":
                    while (this.#buffer.length > 0 && e.data.time > this.#buffer[0].time)
                        this.#buffer.shift();
                    this.#currentPosition = 0;
                    this.#stretcher.reset();
                    this.#updateTime(false);
                    this.#postFeedback('ok');
                    break;
                case "setVolume":
                    this.#volume = e.data.value;
                    this.#postFeedback('ok');
                    break;
                case "setPlaybackRate": {
                    const nextRate = Math.min(4, Math.max(0.25, e.data.value));
                    if (nextRate !== this.#playbackRate) {
                        const wasStretched = this.#playbackRate !== 1;
                        this.#playbackRate = nextRate;
                        this.#stretcher.setPlaybackRate(nextRate);
                        if (wasStretched && nextRate === 1) {
                            this.#returnStretcherInputToBuffer();
                        }
                        this.#updateTime(false);
                    }
                    this.#postFeedback('ok');
                    break;
                }
                default:
                    this.#log('unexpected data: ', e.data);
                    break;
            }
        };
    }

    #returnStretcherInputToBuffer() {
        const residual = this.#stretcher.drainRemainingInput();
        if (!residual || residual.samples.length === 0) return;

        if (this.#currentPosition > 0 && this.#buffer.length > 0) {
            const head = this.#buffer[0];
            if (this.#currentPosition < head.content.length) {
                const sliced = head.content.subarray(this.#currentPosition);
                this.#buffer[0] = {
                    pktpos: head.pktpos,
                    time: head.time + this.#currentPosition / sampleRate,
                    length: sliced.length,
                    content: sliced,
                };
            } else {
                this.#buffer.shift();
            }
            this.#currentPosition = 0;
        }

        this.#buffer.unshift({
            pktpos: 0,
            time: residual.time,
            length: residual.samples.length,
            content: residual.samples,
        });
    }

    #postFeedback(type: AudioFeedbackData['type']) {
        this.port.postMessage({
            type,
            isPlaying: this.#playing,
            bufferLength: this.#buffer.length,
            bufferSize: this.#buffer.reduce((a, b) => a + b.content.length * 4, 0),
            frameLength: this.#buffer[0]?.length,
            time: this.#time,
            headTime: this.#stretcher.headTime ?? this.#buffer[0]?.time,
            tailTime: this.#buffer.at(-1)?.time,
        } satisfies AudioFeedbackData);
    }

    #log(...args: unknown[]) {
        this.port.postMessage(args);
    }

    #pullInput(needed: number) {
        while (this.#stretcher.inputLength < needed && this.#buffer.length > 0) {
            const frame = this.#buffer[0];
            const avail = frame.content.length - this.#currentPosition;
            if (avail <= 0) {
                this.#buffer.shift();
                this.#currentPosition = 0;
                continue;
            }
            const startTime = frame.time + this.#currentPosition / sampleRate;
            const samples = this.#currentPosition === 0
                ? frame.content
                : frame.content.subarray(this.#currentPosition);
            this.#stretcher.pushInput(samples, startTime);
            this.#buffer.shift();
            this.#currentPosition = 0;
        }
    }

    process(
        _inputs: Float32Array[][],
        outputs: Float32Array[][]
    ) {
        if (!this.#playing) return true;

        try {
            const channel = outputs[0][0];
            if (this.#playbackRate !== 1) {
                const written = this.#stretcher.pullOutput(
                    channel,
                    this.#volume,
                    (needed) => this.#pullInput(needed),
                    true,
                );
                if (written < channel.length) {
                    channel.fill(0, written);
                }
                this.#updateTime();
                if (this.#buffer.length == 0
                    && this.#stretcher.inputLength < this.#stretcher.windowSize
                    && this.#stretcher.bufferedOutputSamples === 0)
                {
                    this.#log('buffer exhausted!');
                }
                return true;
            }

            let fillPosition = 0;
            if (this.#stretcher.bufferedOutputSamples > 0) {
                fillPosition = this.#stretcher.pullOutput(channel, this.#volume, undefined, false);
            }

            while (fillPosition < channel.length && this.#buffer.length > 0) {
                const content = this.#buffer[0].content;
                const end = channel.length - fillPosition + this.#currentPosition;
                const part = content
                    .subarray(this.#currentPosition, Math.min(content.length, end))
                    .map((x) => x * this.#volume);
                channel.set(part, fillPosition);
                fillPosition += part.length;
                if (end < content.length) {
                    this.#currentPosition = end;
                    break;
                } else {
                    // this buffer entry is used up
                    this.#buffer.shift();
                    this.#currentPosition = 0;
                    if (end == content.length)
                        break;
                }
            }
            if (fillPosition < channel.length) {
                channel.fill(0, fillPosition);
            }
            this.#updateTime();

            if (this.#buffer.length == 0 && this.#stretcher.bufferedOutputSamples === 0) {
                this.#log('buffer exhausted!');
            }
        } catch (e) {
            this.#log('worklet error:', e);
        }

        return true;
    }
}

registerProcessor("decoded-audio-loader", DecodedAudioLoader);
