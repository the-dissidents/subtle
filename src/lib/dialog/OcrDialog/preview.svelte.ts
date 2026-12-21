import { Playback } from '$lib/frontend/Playback';
import { MAPI, type OcrPreviewFrame, type OcrRect } from '../../API';

// Coalesced single-flight preview loader so scrubbing slider never queues excess backend calls.
export class OcrPreviewState {
  readonly videoPath = Playback.player?.source ?? '';
  readonly hasVideo = !!Playback.player?.streams.some((stream) => stream.type === 'video');
  readonly mediaDuration = Math.max(0, Playback.duration);

  time = $state<number>(
    Playback.position > 0.05
      ? Playback.toMediaTime(Playback.position)
      : Math.min(this.mediaDuration * 0.1, Math.max(0, this.mediaDuration - 0.5))
  );
  frame = $state<OcrPreviewFrame | null>(null);
  displayResolution = $state<[number, number]>(
    Playback.player?.videoSize
      ? [Playback.player.videoSize[0] * (Playback.player.sampleAspectRatio ?? 1), Playback.player.videoSize[1]]
      : [1920, 1080]
  );
  frameLoading = $state<boolean>(false);
  frameError = $state<string>('');
  liveDetectedBoxes = $state<OcrRect[]>([]);

  private fetchBusy = false;
  private pendingTime: number | null = null;

  // Live detection visualization during OCR work: refresh at a throttled interval to avoid
  // disrupting the backend scan with frequent preview-frame grabs.
  private readonly liveIntervalMs = 1000;
  private liveTimer: ReturnType<typeof setInterval> | undefined;
  private liveBusy = false;
  private liveSeq = 0;
  private latestDetection: { time: number; boxes: OcrRect[] } | null = null;

  private renderFrame(frame: OcrPreviewFrame) {
    this.displayResolution = [frame.displayWidth, frame.displayHeight];
    this.frame = frame;
  }

  async request(targetTime: number) {
    if (!this.videoPath || !this.hasVideo) return;
    const clamped = Math.max(
      0,
      Math.min(this.mediaDuration > 0 ? this.mediaDuration : targetTime, targetTime),
    );
    this.time = clamped;

    if (this.fetchBusy) {
      this.pendingTime = clamped;
      return;
    }

    this.fetchBusy = true;
    this.frameLoading = true;
    this.frameError = '';

    let nextToLoad: number | null = clamped;
    while (nextToLoad !== null) {
      const time = nextToLoad;
      nextToLoad = null;
      try {
        const frame = await MAPI.ocrGrabPreviewFrame(this.videoPath, -1, time, 960);
        this.renderFrame(frame);
        this.frameError = '';
      } catch (error) {
        this.frameError = String(error);
      }
      if (this.pendingTime !== null) {
        nextToLoad = this.pendingTime;
        this.pendingTime = null;
      }
    }

    this.frameLoading = false;
    this.fetchBusy = false;
  }

  step(delta: number) {
    const next = Math.max(0, Math.min(this.mediaDuration, this.time + delta));
    void this.request(next);
  }

  jumpToPlayhead() {
    void this.request(Math.max(0, Playback.toMediaTime(Playback.position)));
  }

  setDetection(time: number, boxes: OcrRect[]) {
    this.latestDetection = { time, boxes };
  }

  private async refreshLivePreview() {
    if (!this.latestDetection || this.liveBusy || !this.videoPath || !this.hasVideo) return;
    this.liveBusy = true;
    const seq = this.liveSeq;
    try {
      const frame = await MAPI.ocrGrabPreviewFrame(this.videoPath, -1, this.latestDetection.time, 960);
      if (seq !== this.liveSeq) return;
      this.renderFrame(frame);
      this.time = frame.time;
      this.liveDetectedBoxes = this.latestDetection.boxes;
    } catch {
      // Live preview is best-effort; do not disturb OCR with preview errors.
    } finally {
      if (seq === this.liveSeq) this.liveBusy = false;
    }
  }

  stopLivePreview() {
    if (this.liveTimer !== undefined) {
      clearInterval(this.liveTimer);
      this.liveTimer = undefined;
    }
    this.liveSeq += 1;
    this.liveBusy = false;
    this.latestDetection = null;
    this.liveDetectedBoxes = [];
  }

  startLivePreview() {
    this.stopLivePreview();
    this.liveTimer = setInterval(() => void this.refreshLivePreview(), this.liveIntervalMs);
  }
}
