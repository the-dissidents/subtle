"""WhisperX worker. All inference receives samples, never a path to a remote service."""
import gc
import json
import math
import os
import sys
from pathlib import Path

# Keep framework caches in the same private environment as the model files.
for key in ("TORCH_HOME", "HF_HOME", "MPLCONFIGDIR", "NUMBA_CACHE_DIR"):
    os.environ[key] = str(Path(key.lower()).resolve())


def decode(job):
    import av
    import numpy as np

    # Place resampled frames on the PTS clock. Preserve gaps and trim seek preroll.
    start, end = job["start"], job["end"]
    rate = 16000
    audio = np.zeros(round((end - start) * rate), dtype=np.float32)
    with av.open(job["media"]) as media:
        stream = next(s for s in media.streams.audio if s.index == job["track"])
        if start > 2:
            media.seek(int((start - 2) * av.time_base))
        converter = av.AudioResampler(format="flt", layout="mono", rate=rate)
        cursor = None

        def append(frame):
            nonlocal cursor
            if frame.pts is not None:
                cursor = round((float(frame.pts * frame.time_base) - start) * rate)
            if cursor is None:
                raise ValueError("missing audio timestamp")
            left = max(0, cursor)
            right = min(len(audio), cursor + frame.samples)
            if right > left:
                audio[left:right] = frame.to_ndarray()[0, left - cursor:right - cursor]
            cursor += frame.samples

        for frame in media.decode(stream):
            for output in converter.resample(frame):
                append(output)
            if cursor is not None and cursor >= len(audio):
                break
        for output in converter.resample(None):
            append(output)
    return audio


def timed_lines(segments, language):
    # Preserve the original transcript when alignment omits words or punctuation.
    separator = "" if language in ("zh", "ja") else " "
    limit = 20 if not separator else 42
    for segment in segments:
        words = segment.get("words", [])
        text = segment["text"].strip()
        if not text:
            continue
        joined = "".join(w["word"] for w in words)
        if ("".join(joined.split()) != "".join(text.split()) or
                any(not all(math.isfinite(w.get(k, math.nan)) for k in ("start", "end"))
                    for w in words)):
            yield [segment["start"], segment["end"], text, None]
            continue
        line = None
        for word in words:
            speaker = word.get("speaker")
            token = word["word"].strip()
            if not token:
                continue
            if line:
                candidate = line[2] + separator + token
                changed = speaker and line[3] and speaker != line[3]
                if (changed or word["start"] - line[1] > 0.65 or
                        len(candidate) > limit or word["end"] - line[0] > 6):
                    yield line
                    line = None
            if line is None:
                line = [word["start"], word["end"], token, speaker]
            else:
                line[1] = word["end"]
                line[2] = candidate
                line[3] = line[3] or speaker
        if line:
            yield line


def make_srt(segments, job):
    def timestamp(ms):
        seconds, millis = divmod(ms, 1000)
        minutes, seconds = divmod(seconds, 60)
        hours, minutes = divmod(minutes, 60)
        return f"{hours:02}:{minutes:02}:{seconds:02},{millis:03}"

    # Merge only two short, consecutive turns. Never reveal a late reply early.
    cues = []
    for start, end, text, speaker in timed_lines(segments, job["language"]):
        if cues:
            a, b, first, who = cues[-1]
            speed = 12 if job["language"] in ("zh", "ja") else 20
            if (who and speaker and speaker != who and 0 <= start - b <= 0.25
                    and start - a <= 0.8 and end - a >= 0.83
                    and len(first) + len(text) <= speed * (end - a)):
                cues[-1] = [a, end, f"-{first}\n-{text}", None]
                continue
        cues.append([start, end, text, speaker])

    # Convert to the subtitle clock once, after all local boundary decisions.
    origin = job["start"] - job["offset"]
    result = []
    for start, end, text, _ in cues:
        left = max(0, round(1000 * (origin + max(0, start))))
        right = round(1000 * min(origin + end, job["end"] - job["offset"]))
        if right > left:
            result.append(f"{len(result)+1}\n{timestamp(left)} --> {timestamp(right)}\n{text}")
    return "\n\n".join(result)


def progress(stage):
    return lambda percent: emit(stage, done=percent, total=100)


def recognize(job, audio, device):
    import whisperx
    language = job["language"]
    emit("recognize")
    # Only the speech recognizer uses optional FP16. Alignment and speaker
    # clustering stay in full precision, and CPU always uses the FP32 baseline.
    precision = "float16" if device == "cuda" and job.get("half") else "float32"
    model = whisperx.load_model(str(Path("asr").resolve()), device, language=language,
                               compute_type=precision, local_files_only=True,
                               threads=max(1, (os.cpu_count() or 2) // 2))
    # Keep the same decoding settings and bound activation memory on laptop GPUs.
    result = model.transcribe(audio, batch_size=1, language=language,
                              progress_callback=progress("recognize"))
    del model
    gc.collect()
    if device == "cuda":
        import torch
        torch.cuda.empty_cache()
    if not result["segments"]:
        return result
    emit("align")
    aligner, metadata = whisperx.load_align_model(
        language, device, model_name=str(Path(language).resolve()))
    return whisperx.align(result["segments"], aligner, metadata, audio, device,
                          progress_callback=progress("align"))


def transcribe(job):
    # Reserve stdout for IPC. Dependencies may print status messages and transcripts.
    global emit
    output = sys.stdout
    sys.stdout = sys.stderr

    def report(stage, **fields):
        print(json.dumps(dict(stage=stage, **fields)), file=output, flush=True)

    emit = report
    os.environ["NLTK_DATA"] = str(Path("nltk_data").resolve())
    device = "cpu"
    if job.get("gpu"):
        emit("cudaInit")
        # The CUDA wheel supplies the matching cuBLAS and cuDNN libraries for
        # CTranslate2. Only change DLL search paths inside this isolated worker.
        overlay = Path("cuda").resolve()
        sys.path.insert(0, str(overlay))
        os.environ["PATH"] = str(overlay / "torch/lib") + os.pathsep + os.environ["PATH"]
        import torch
        import ctranslate2
        if not torch.cuda.is_available() or not ctranslate2.get_cuda_device_count():
            emit("cudaError")
            raise RuntimeError("CUDA unavailable")
        device = "cuda"
        torch.backends.cuda.matmul.allow_tf32 = False
        torch.backends.cudnn.allow_tf32 = False
        emit("cudaReady")
    emit("decode")
    audio = decode(job)
    result = recognize(job, audio, device)
    if result["segments"]:
        from whisperx.diarize import DiarizationPipeline, assign_word_speakers
        emit("speakers")
        gc.collect()
        if device == "cuda":
            torch.cuda.empty_cache()
        pipeline = DiarizationPipeline(model_name=str(Path("dia").resolve()), device=device)
        turns = pipeline(audio, progress_callback=progress("speakers"))
        result = assign_word_speakers(turns, result)
    review = any(not segment.get("words") or
                 any("speaker" not in word or "start" not in word or "end" not in word
                     for word in segment["words"]) for segment in result["segments"])
    if review:
        emit("review")
    emit("complete", srt=make_srt(result["segments"], job))
