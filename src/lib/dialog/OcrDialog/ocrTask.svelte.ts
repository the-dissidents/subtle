import { _, unwrapFunctionStore } from 'svelte-i18n';
import {
  MAPI,
  type OcrAnchor,
  type OcrRect,
  type OcrSourceConfig,
} from '../../API';
import type { Subtitles } from '$lib/core/Subtitles.svelte';
import {
  ocrCuesToSubtitles,
  type OcrRegionStyleAssignment,
} from '$lib/core/OcrUtils';

const translate = unwrapFunctionStore(_);

export type OcrTaskCallbacks = {
  onStart: () => void;
  onStop: () => void;
  onCompleted: () => void;
  onDetection: (time: number, boxes: OcrRect[]) => void;
};

export type OcrTaskStartParams = {
  path: string;
  language: string;
  confidenceThreshold: number;
  startTime: number | null;
  endTime: number | null;
  source: OcrSourceConfig;
  anchors?: readonly OcrAnchor[];
  assignments?: readonly OcrRegionStyleAssignment[];
};

export class OcrTaskRunner {
  isRunning = $state(false);
  isPaused = $state(false);
  isCancelling = $state(false);
  progressRatio = $state(0);
  progressTimestamp = $state(0);
  recognizedCount = $state(0);
  progressSpeedUp = $state(0);
  noticeMessage = $state('');
  errorMessage = $state('');
  completedSubs: Subtitles | null = null;
  activeTaskId = $state<number | null>(null);
  private taskSeq = Math.floor(Math.random() * 1_000_000) + 1;
  private cancelWaiter: (() => void) | null = null;

  constructor(private readonly callbacks: OcrTaskCallbacks) {}

  resetProgress() {
    this.progressRatio = 0;
    this.progressTimestamp = 0;
    this.recognizedCount = 0;
    this.progressSpeedUp = 0;
  }

  async start(params: OcrTaskStartParams) {
    this.errorMessage = '';
    this.noticeMessage = '';
    this.resetProgress();
    this.isCancelling = false;
    this.isPaused = false;
    this.isRunning = true;
    this.callbacks.onStart();

    this.taskSeq += 1;
    const taskId = this.taskSeq;
    this.activeTaskId = taskId;
    const anchors = params.anchors ?? [];
    const assignments = params.assignments;

    try {
      await MAPI.ocrStartTask(
        {
          taskId,
          path: params.path,
          language: params.language,
          confidenceThreshold: params.confidenceThreshold,
          startTime: params.startTime,
          endTime: params.endTime,
          source: params.source,
        },
        (ev) => {
          if (this.activeTaskId !== taskId) return;
          switch (ev.event) {
            case 'progress':
              this.progressRatio = ev.data.progress;
              this.progressTimestamp = ev.data.currentTime;
              this.recognizedCount = ev.data.recognizedCount;
              this.progressSpeedUp = ev.data.speedUp;
              break;
            case 'detectedBoxes':
              this.callbacks.onDetection(ev.data.time, ev.data.boxes);
              break;
            case 'notice':
              this.noticeMessage = ev.data.message;
              break;
            case 'cancelled': {
              this.isRunning = false;
              this.isPaused = false;
              this.isCancelling = false;
              this.activeTaskId = null;
              this.callbacks.onStop();
              const parsed = ocrCuesToSubtitles(
                ev.data.cues,
                params.confidenceThreshold,
                anchors,
                assignments,
              );
              if (parsed && parsed.entries.length > 0) {
                this.recognizedCount = parsed.entries.length;
                this.completedSubs = parsed;
                this.noticeMessage = translate('ocrdialog.cancelled-retained', {
                  values: { n: parsed.entries.length },
                });
              } else {
                this.noticeMessage = translate('ocrdialog.cancelled');
              }
              const waiter = this.cancelWaiter;
              this.cancelWaiter = null;
              waiter?.();
              break;
            }
            case 'error': {
              this.isRunning = false;
              this.isPaused = false;
              this.isCancelling = false;
              this.activeTaskId = null;
              this.callbacks.onStop();
              this.errorMessage = ev.data.message;
              const waiter = this.cancelWaiter;
              this.cancelWaiter = null;
              waiter?.();
              break;
            }
            case 'completed': {
              this.progressRatio = 1;
              this.isRunning = false;
              this.isPaused = false;
              this.isCancelling = false;
              this.activeTaskId = null;
              this.callbacks.onStop();
              const parsed = ocrCuesToSubtitles(
                ev.data.cues,
                params.confidenceThreshold,
                anchors,
                assignments,
              );
              if (!parsed || parsed.entries.length === 0) {
                this.recognizedCount = 0;
                this.errorMessage = translate('ocrdialog.empty-result');
                return;
              }
              this.recognizedCount = parsed.entries.length;
              this.completedSubs = parsed;
              this.callbacks.onCompleted();
              break;
            }
          }
        }
      );
    } catch (error) {
      this.isRunning = false;
      this.isPaused = false;
      this.isCancelling = false;
      this.activeTaskId = null;
      this.callbacks.onStop();
      this.errorMessage = String(error);
    }
  }

  async setPaused(paused: boolean) {
    if (!this.isRunning || this.activeTaskId === null || this.isCancelling) return;
    const updated = await MAPI.ocrSetTaskPaused(this.activeTaskId, paused);
    if (updated) this.isPaused = paused;
  }

  async togglePause() {
    await this.setPaused(!this.isPaused);
  }

  async cancel() {
    if (!this.isRunning || this.activeTaskId === null || this.isCancelling) return;
    this.isCancelling = true;
    await MAPI.ocrCancelTask(this.activeTaskId);
  }

  async shutdown() {
    if (this.activeTaskId === null) return;
    const pendingTaskId = this.activeTaskId;
    const waitForCancelled = new Promise<void>((resolve) => {
      this.cancelWaiter = resolve;
    });
    try {
      await MAPI.ocrCancelTask(pendingTaskId);
      await Promise.race([
        waitForCancelled,
        new Promise<void>((resolve) => setTimeout(resolve, 5000)),
      ]);
    } catch {
      // ignore cancellation failure and close with whatever result is available
    }
    if (this.activeTaskId === pendingTaskId) this.activeTaskId = null;
    this.cancelWaiter = null;
  }
}
