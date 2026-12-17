#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Measures how fast Qwen3-TTS speaks on this computer's graphics card.

    scripts/spike-qwen.py               both model sizes, with your own voices
    scripts/spike-qwen.py --size 0.6b   only the small one
    scripts/spike-qwen.py --delete      removes everything it downloaded

It builds qwentts.cpp (a fixed version, from GitHub) and downloads its models
(about 3.4 GB, from Hugging Face) into ~/.cache/transmogrify-qwen. Nothing is
installed, and Transmogrify itself is not changed. The results and recordings
to listen to end up in the "results" folder there.

Needs git, cmake, a C++ compiler, and either CUDA (nvcc) or the Vulkan tools.
On Arch or CachyOS: sudo pacman -S --needed git cmake vulkan-headers \
    vulkan-icd-loader spirv-headers shaderc
"""

import argparse
import base64
import json
import os
import shutil
import statistics
import subprocess
import sys
import time
import urllib.request
import wave
from pathlib import Path

REPO = "https://github.com/ServeurpersoCom/qwentts.cpp.git"
COMMIT = "f7e9ad57e01b2fb6a3f55785d683e09a19cc0153"
MODELS = "https://huggingface.co/Serveurperso/Qwen3-TTS-GGUF/resolve/main/"
CODEC = "qwen-tokenizer-12hz-Q8_0.gguf"
RATE = 24_000
CACHE = Path(os.environ.get("XDG_CACHE_HOME") or Path.home() / ".cache")
WORK = CACHE / "transmogrify-qwen"
DATA = Path(os.environ.get("XDG_DATA_HOME") or Path.home() / ".local/share")
PRESETS = DATA / "transmogrify/presets"
LINES = [
    "Nice shot!",
    "I think they went around the back, so watch the stairs.",
    "Give me a second, I need to reload and then we can push together.",
    "One two three, testing. Is my microphone working, or am I talking to "
    "myself again?",
]


def stop(message):
    sys.exit(f"error: {message}")


def run(*command, **options):
    print("$", *command, flush=True)
    if subprocess.run(command, **options).returncode != 0:
        stop(f"{command[0]} failed (see above)")


def find_nvcc():
    for path in (shutil.which("nvcc"), "/opt/cuda/bin/nvcc", "/usr/local/cuda/bin/nvcc"):
        if path and Path(path).exists():
            return path
    return None


def build(backend):
    """Builds the server once per backend; returns its path."""
    source, out = WORK / "qwentts.cpp", WORK / f"build-{backend}"
    server = out / "tts-server"
    if server.exists():
        return server
    if not (source / ".git").exists():
        run("git", "clone", REPO, str(source))
    run("git", "-C", str(source), "checkout", "--quiet", COMMIT)
    run("git", "-C", str(source), "submodule", "update", "--init", "--depth", "1")
    flags = ["-DGGML_VULKAN=ON"]
    if backend == "cuda":
        flags = ["-DGGML_CUDA=ON", f"-DCMAKE_CUDA_COMPILER={find_nvcc()}"]
    run("cmake", "-S", str(source), "-B", str(out), "-DCMAKE_BUILD_TYPE=Release", *flags)
    run("cmake", "--build", str(out), "--target", "tts-server", "-j", str(os.cpu_count()))
    return server


def download(name):
    path = WORK / "models" / name
    if path.exists():
        return path
    path.parent.mkdir(parents=True, exist_ok=True)
    part = path.with_suffix(".part")
    with urllib.request.urlopen(MODELS + name) as reply, open(part, "wb") as file:
        total, done = int(reply.headers.get("Content-Length") or 0), 0
        while block := reply.read(1 << 20):
            file.write(block)
            done += len(block)
            print(f"\r{name}: {done >> 20} / {total >> 20} MB", end="", flush=True)
    print()
    if total and done != total:
        stop(f"the download of {name} was cut off; run this again")
    part.rename(path)
    return path


def gpu_memory():
    """Megabytes in use on the first NVIDIA card, if there is one."""
    try:
        out = subprocess.run(
            ["nvidia-smi", "--query-gpu=memory.used", "--format=csv,noheader,nounits"],
            capture_output=True, text=True, check=True,
        ).stdout
        return int(out.split()[0])
    except (OSError, subprocess.CalledProcessError, ValueError, IndexError):
        return None


class Server:
    def __init__(self, program, talker, codec, port):
        self.url = f"http://127.0.0.1:{port}"
        self.log_path = WORK / "results" / f"{talker.stem}.log"
        self.log = open(self.log_path, "w")
        started = time.monotonic()
        self.process = subprocess.Popen(
            [str(program), "--model", str(talker), "--codec", str(codec),
             "--port", str(port), "--lang", "English"],
            stdout=self.log, stderr=subprocess.STDOUT,
        )
        while True:
            if self.process.poll() is not None:
                stop(f"the server stopped; see {self.log_path}")
            try:
                urllib.request.urlopen(self.url + "/health", timeout=1).close()
                break
            except OSError:
                if time.monotonic() - started > 180:
                    self.close()
                    stop(f"the server did not start; see {self.log_path}")
                time.sleep(0.1)
        self.load_time = time.monotonic() - started

    def post(self, path, body):
        request = urllib.request.Request(
            self.url + path, json.dumps(body).encode(), {"Content-Type": "application/json"}
        )
        return urllib.request.urlopen(request, timeout=180)

    def add_voice(self, name, sample, text):
        body = {"name": name, "wav_b64": base64.b64encode(sample.read_bytes()).decode()}
        if text:
            body["ref_text"] = text
        self.post("/v1/audio/voices", body).close()

    def speak(self, text, voice):
        """Returns the sound and the seconds until it began and ended."""
        body = {"input": text, "response_format": "pcm", "seed": 1}
        if voice:
            body["voice"] = voice
        started = time.monotonic()
        first, sound = None, b""
        with self.post("/v1/audio/speech", body) as reply:
            while block := reply.read1(1 << 16):
                first = first or time.monotonic() - started
                sound += block
        return sound, first or 0.0, time.monotonic() - started

    def close(self):
        self.process.terminate()
        try:
            self.process.wait(10)
        except subprocess.TimeoutExpired:
            self.process.kill()
        self.log.close()


def keeps_up(first, total, sound):
    """Whether the speech is made at least as fast as it plays."""
    return total - first <= len(sound) / 2 / RATE


def measure(size, program, codec, voices, port):
    talker = download(f"qwen-talker-{size}-base-Q8_0.gguf")
    before = gpu_memory()
    server = Server(program, talker, codec, port)
    rows = []
    try:
        ready = []
        for name, sample, text in voices:
            try:
                server.add_voice(name, sample, text)
                ready.append(name)
            except OSError as err:
                print(f"skipping the voice {name}: {err}")
        # The first sentence also prepares the graphics card.
        server.speak("Warming up.", ready[0] if ready else None)
        for voice in ready or [None]:
            for number, line in enumerate(LINES, 1):
                sound, first, total = server.speak(line, voice)
                length = len(sound) / 2 / RATE
                if not length:
                    print(f"nothing was spoken for: {line}")
                    continue
                label = voice or "no-voice"
                name = "".join(c if c.isalnum() or c in "-_" else "_" for c in label)
                with wave.open(str(WORK / "results" / f"{size}-{name}-{number}.wav"), "wb") as out:
                    out.setnchannels(1)
                    out.setsampwidth(2)
                    out.setframerate(RATE)
                    out.writeframes(sound)
                rows.append((label, number, first, total, length, keeps_up(first, total, sound)))
        memory = gpu_memory()
    finally:
        server.close()
    used = memory - before if memory is not None and before is not None else None
    return server.load_time, used, rows


def main():
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--size", choices=["0.6b", "1.7b"], help="test only this model size")
    parser.add_argument("--backend", choices=["cuda", "vulkan"], help="default: cuda if it is installed")
    parser.add_argument("--sample", type=Path, help="a WAV file to clone instead of your voices")
    parser.add_argument("--text", help="what is said in --sample; makes the copy closer")
    parser.add_argument("--port", type=int, default=8793)
    parser.add_argument("--delete", action="store_true", help=f"delete {WORK} and stop")
    options = parser.parse_args()
    if options.delete:
        shutil.rmtree(WORK, ignore_errors=True)
        print(f"deleted {WORK}")
        return

    backend = options.backend or ("cuda" if find_nvcc() else "vulkan")
    if backend == "cuda" and not find_nvcc():
        stop("nvcc was not found; install cuda or use --backend vulkan")
    needed = ["git", "cmake", "c++"] + (["glslc"] if backend == "vulkan" else [])
    missing = [tool for tool in needed if not shutil.which(tool)]
    if missing:
        stop(f"not installed: {', '.join(missing)} (see --help)")
    if options.sample:
        if not options.sample.is_file():
            stop(f"{options.sample} does not exist")
        voices = [(options.sample.stem.lower(), options.sample, options.text)]
    else:
        found = sorted(PRESETS.glob("*/reference.wav"))[:3]
        voices = [(path.parent.name.lower(), path, None) for path in found]

    (WORK / "results").mkdir(parents=True, exist_ok=True)
    program = build(backend)
    codec = download(CODEC)
    report = [f"Qwen3-TTS through qwentts.cpp {COMMIT[:7]}, {backend}, Q8_0"]
    for size in [options.size] if options.size else ["0.6b", "1.7b"]:
        load, memory, rows = measure(size, program, codec, voices, options.port)
        if not rows:
            report.append(f"\n{size}: nothing was spoken")
            continue
        report.append(
            f"\n{size}: loads in {load:.1f} s, "
            + (f"uses {memory} MB of graphics memory" if memory is not None else "memory unknown")
        )
        report.append("  voice             line  first sound  all of it  length  speed  keeps up")
        for voice, number, first, total, length, steady in rows:
            report.append(
                f"  {voice[:16]:16}  {number:4}  {first * 1000:8.0f} ms  {total:7.2f} s"
                f"  {length:4.1f} s  {length / total:4.1f}x  {'yes' if steady else 'NO'}"
            )
        report.append(
            f"  typical: first sound after {statistics.median(r[2] for r in rows) * 1000:.0f} ms, "
            f"{statistics.median(r[4] / r[3] for r in rows):.1f}x as fast as talking"
        )
    text = "\n".join(report)
    (WORK / "results" / "report.txt").write_text(text + "\n")
    print(f"\n{text}\n\nRecordings and this report: {WORK / 'results'}")


if __name__ == "__main__":
    main()
