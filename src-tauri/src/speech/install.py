"""Install a pinned, private Whisper Turbo environment without touching system Python."""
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


def download(item, advance):
    path = Path(item["path"])
    path.parent.mkdir(parents=True, exist_ok=True)
    part = path.with_name(path.name + ".part")
    request = urllib.request.Request(item["url"])
    offset = part.stat().st_size if part.exists() else 0
    if 0 < offset < item["size"]:
        request.add_header("Range", f"bytes={offset}-")
    opener = urllib.request.build_opener()
    with opener.open(request, timeout=25) as response:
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


def install_cuda(wheels):
    # Extract NVIDIA libraries only inside the private runtime.
    emit("cudaInstall")
    target = Path("cuda")
    target.mkdir(exist_ok=True)
    for wheel in wheels:
        with zipfile.ZipFile(wheel) as archive:
            archive.extractall(target)
    (target / "ready").touch()
    for wheel in wheels:
        Path(wheel).unlink(missing_ok=True)


def install(items):
    pending = []
    checked = 0
    total_size = sum(i["size"] for i in items)
    for item in items:
        path = Path(item["path"])
        emit("verify", done=checked, total=total_size)
        if not valid(path, item):
            # Never silently replace a corrupt cache without a new size confirmation.
            if path.exists() and path.stat().st_size == item["size"]:
                path.unlink()
                raise ValueError("checksum")
            pending.append(item)
        checked += item["size"]
    total = sum(i["size"] for i in pending)
    gpu_wheels = [i["path"] for i in items if i["path"].startswith("gpu/")]
    unpack = 2_000_000_000 if gpu_wheels else 0
    if not Path("ready").exists():
        unpack += 2_000_000_000
    if shutil.disk_usage(".").free < total + unpack:
        raise OSError("space")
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

    if pending:
        emit("download", done=0, total=total)
    with concurrent.futures.ThreadPoolExecutor(4) as pool:
        jobs = [pool.submit(download, item, advance) for item in pending]
        for job in concurrent.futures.as_completed(jobs):
            job.result()
    if not Path("ready").exists():
        install_runtime(items)
    if gpu_wheels:
        install_cuda(gpu_wheels)


def install_runtime(items):
    emit("install")
    # Install only verified wheels. An interrupted install is rebuilt on retry.
    wheels = [i["path"] for i in items if i["path"].startswith("wheels/")]
    subprocess.run([sys.executable, "-I", "-m", "pip", "install", "--no-index",
                    "--no-deps", "--no-compile", "--force-reinstall", *wheels],
                   check=True, stdout=sys.stderr)
    subprocess.run([sys.executable, "-I", "-c",
                    "import mlx_whisper, av" if Path("asr/weights.safetensors").is_file()
                    else "import faster_whisper, av"],
                   check=True, stdout=sys.stderr)
    Path("ready").touch()
    for wheel in wheels:
        Path(wheel).unlink(missing_ok=True)
    Path("runtime.tar.gz").unlink(missing_ok=True)


if __name__ == "__main__":
    job = json.load(sys.stdin.buffer)
    try:
        install(job["items"])
    except urllib.error.HTTPError as error:
        emit({429: "rateLimit"}.get(error.code, "network"))
        sys.exit(1)
    except (urllib.error.URLError, TimeoutError, ConnectionError):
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
        try:
            transcribe(job)
        except (RuntimeError, ImportError, OSError, MemoryError) as error:
            if job.get("mlx"):
                emit("mlxError")
            elif job.get("gpu") and any(key in str(error).lower() for key in
                                      ("cuda", "cudnn", "cublas", "out of memory")):
                emit("cudaError")
            raise
