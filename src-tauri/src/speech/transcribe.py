"""Whisper large-v3-turbo worker. Keep all audio and prompts local."""
import json
import math
import os
import sys
from pathlib import Path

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


def subtitle_words(words, language):
    # Turbo may split contractions into adjacent tokens such as " l" and
    # "'hôtel". Keep those together before applying line length limits.
    result = []
    for word in words:
        if (result and language in ("fr", "en") and word.word
                and not word.word[0].isspace()):
            result[-1]["word"] += word.word
            result[-1]["end"] = word.end
        else:
            result.append(dict(word=word.word, start=word.start, end=word.end))
    return result


def transcribe(job):
    # Keep library output away from the JSON event stream.
    global emit
    output = sys.stdout
    sys.stdout = sys.stderr

    def report(stage, **fields):
        print(json.dumps(dict(stage=stage, **fields)), file=output, flush=True)

    emit = report
    emit("decode")
    audio = decode(job)
    if job.get("mlx"):
        # PyAV already selected the track and trimmed the audio. Passing the
        # sample array keeps MLX independent of any system ffmpeg executable.
        emit("recognize")
        import mlx.core as mx
        import mlx_whisper
        if not mx.metal.is_available():
            raise RuntimeError("Metal unavailable")
        mx.set_default_device(mx.gpu)
        result = mlx_whisper.transcribe(
            audio, path_or_hf_repo=str(Path("asr").resolve()),
            language=job["language"], initial_prompt=job["prompt"].strip() or None,
            word_timestamps=True, verbose=None,
        )
        emit("complete", srt=make_srt(result["segments"], job))
        return

    device = "cuda" if job["gpu"] else "cpu"
    if job["gpu"]:
        emit("cudaInit")
        # Scope CUDA DLL lookup to this worker, independent of system CUDA.
        bins = list(Path("cuda/nvidia").resolve().glob("*/bin"))
        os.environ["PATH"] = os.pathsep.join([*map(str, bins), os.environ["PATH"]])

    from faster_whisper import WhisperModel
    emit("recognize")
    precision = "float16" if job["gpu"] and job["half"] else "float32"
    model = WhisperModel(str(Path("asr").resolve()), device=device,
                         compute_type=precision, local_files_only=True)
    segments, _ = model.transcribe(audio, language=job["language"], vad_filter=True,
                                   word_timestamps=True, initial_prompt=job["prompt"].strip() or None)
    # Consume the lazy decoder once and preserve word offsets on the media clock.
    def timed_segments():
        for segment in segments:
            emit("recognize", done=segment.end, total=job["end"] - job["start"])
            yield dict(start=segment.start, end=segment.end, text=segment.text,
                       words=subtitle_words(segment.words or [], job["language"]))

    emit("complete", srt=make_srt(timed_segments(), job))
