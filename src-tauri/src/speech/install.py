"""Install a pinned, private WhisperX environment without touching system Python."""
import concurrent.futures
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys
import threading
import urllib.error
import urllib.request
import zipfile
import time


def emit(stage, **fields):
    print(json.dumps(dict(stage=stage, **fields)), flush=True)


def valid(path, item):
    if not path.exists() or path.stat().st_size != item["size"]:
        return False
    # Hugging Face uses Git blob IDs for small files and SHA256 for LFS.
    digest = hashlib.sha256()
    if len(item["sha"]) == 40:
        digest = hashlib.sha1(f"blob {item['size']}\0".encode())
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest() == item["sha"]


def download(item, token, advance):
    path = Path(item["path"])
    path.parent.mkdir(parents=True, exist_ok=True)
    part = path.with_name(path.name + ".part")
    request = urllib.request.Request(item["url"])
    if path.parts[0] == "dia":
        # Never forward the credential to a redirected storage host.
        request.add_unredirected_header("Authorization", "Bearer " + token)
    offset = part.stat().st_size if part.exists() else 0
    if 0 < offset < item["size"]:
        request.add_header("Range", f"bytes={offset}-")
    with urllib.request.urlopen(request, timeout=90) as response:
        with part.open("ab" if response.status == 206 else "wb") as stream:
            if response.status == 206:
                advance(offset)
            while chunk := response.read(1024 * 1024):
                stream.write(chunk)
                advance(len(chunk))
    if not valid(part, item):
        part.unlink()
        raise ValueError("checksum")
    part.replace(path)


def install(items, token):
    pending = []
    for item in items:
        path = Path(item["path"])
        if not valid(path, item):
            # Never silently replace a corrupt cache without a new size confirmation.
            if path.exists() and path.stat().st_size == item["size"]:
                path.unlink()
                raise ValueError("checksum")
            pending.append(item)
    total = sum(i["size"] for i in pending)
    if shutil.disk_usage(".").free < total + (2_000_000_000 if not Path("ready").exists() else 0):
        raise OSError("space")
    # Check gated access before starting multi-gigabyte downloads.
    pending.sort(key=lambda i: not i["path"].startswith("dia/"))
    done = 0
    updated = 0.0
    lock = threading.Lock()

    def advance(amount):
        nonlocal done, updated
        with lock:
            done += amount
            now = time.monotonic()
            if now - updated >= 0.2 or done == total:
                emit("download", done=done, total=total)
                updated = now

    if pending and pending[0]["path"].startswith("dia/"):
        download(pending.pop(0), token, advance)
    with concurrent.futures.ThreadPoolExecutor(4) as pool:
        jobs = [pool.submit(download, item, token, advance) for item in pending]
        for job in concurrent.futures.as_completed(jobs):
            job.result()
    if Path("punkt_tab.zip").exists() and not Path("nltk_data/ready").exists():
        with zipfile.ZipFile("punkt_tab.zip") as archive:
            archive.extractall("nltk_data/tokenizers")
        Path("nltk_data/ready").touch()
    if Path("ready").exists():
        return
    emit("install")
    # Install only verified wheels. An interrupted install is rebuilt on retry.
    wheels = [i["path"] for i in items if i["path"].startswith("wheels/")]
    subprocess.run([sys.executable, "-I", "-m", "pip", "install", "--no-index",
                    "--no-deps", "--no-compile", "--force-reinstall", *wheels],
                   check=True, stdout=sys.stderr)
    subprocess.run([sys.executable, "-I", "-c",
                    "import whisperx.asr, whisperx.alignment, whisperx.diarize, av"],
                   check=True, stdout=sys.stderr)
    Path("ready").touch()
    for wheel in wheels:
        Path(wheel).unlink(missing_ok=True)
    Path("runtime.tar.gz").unlink(missing_ok=True)


if __name__ == "__main__":
    job = json.load(sys.stdin.buffer)
    try:
        install(job["items"], job.pop("token", ""))
    except urllib.error.HTTPError as error:
        emit("auth" if error.code in (401, 403) else "network")
        sys.exit(1)
    except urllib.error.URLError:
        emit("network")
        sys.exit(1)
    except subprocess.CalledProcessError:
        emit("installError")
        sys.exit(1)
    except OSError as error:
        emit("space" if error.errno == 28 or str(error) == "space" else "installError")
        sys.exit(1)
    except ValueError:
        emit("checksum")
        sys.exit(1)
    if "media" in job:
        transcribe(job)
