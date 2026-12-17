#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Changes a recording with an RVC voice in several ways, to compare them.

    scripts/spike-rvc.py voice.pth                       records you for ten seconds
    scripts/spike-rvc.py voice.pth --index voice.index
    scripts/spike-rvc.py voice.pth --pitch 12            an octave higher
    scripts/spike-rvc.py voice.pth --input me.wav
    scripts/spike-rvc.py --delete                        removes what it downloaded

The voice is an RVC model (.pth, or the .zip it came in). Its .index file is
found by itself if it is in the same zip, or the only one in the same folder.
This downloads ONNX Runtime (from PyPI) and the two models every RVC voice needs (370 MB, from
Hugging Face) into ~/.cache/transmogrify-rvc. Nothing is installed, and
Transmogrify itself is not changed. Your recording stays on this computer. The
results and recordings to listen to end up in the "results" folder there, with a copy of the voice in "voice".
"""

import argparse
import hashlib
import math
import os
import pickle
import re
import shutil
import statistics
import struct
import subprocess
import sys
import time
import urllib.request
import venv
import wave
import zipfile
from pathlib import Path

MODELS = (
    "https://huggingface.co/lj1995/VoiceConversionWebUI/resolve/"
    "e6d0c1a17da07c33557852f9dfa2bd44cc75737d/"
)
HUBERT = (
    "hubert_base/pytorch_model.bin",
    "cc8c20f4b90a520757260197a3ff2505705a7adbd20ad9eeaa4e1a9b38442ef5",
)
RMVPE = ("rmvpe.pt", "6d62215f4306e3ca278246188607209f09af3dc77ed4232efdd069798c4ec193")
PACKAGES = ("onnxruntime-webgpu==1.27.0", "numpy")
GRAPHS = Path(__file__).resolve().parent.parent / "crates/transmogrify-core/rvc"
WORK = Path(os.environ.get("XDG_CACHE_HOME") or Path.home() / ".cache") / "transmogrify-rvc"
SECONDS = 10
# Milliseconds of sound changed at once, and waited for to know what follows.
SIZES = [(80, 0), (80, 60)]
LIVELY = 1.6  # How much further the pitch moves in the livelier version.
CLOSE, SPARED = 0.7, 0.33  # How much of the index is used; and where there is no pitch.
STEPS = {
    "v1-32k": (10, 4, 2, 2, 2), "v1-40k": (10, 10, 2, 2), "v1-48k": (10, 6, 2, 2, 2),
    "v2-32k": (10, 8, 2, 2), "v2-40k": (10, 10, 2, 2), "v2-48k": (12, 10, 2, 2),
}  # fmt: skip
WEIGHT = re.compile(
    rb"[a-z][\w.]*\.(?:weight|bias|gamma|beta|running_mean|running_var|emb_rel_[kv]|weight_[gv]"
    rb"|(?:weight|bias)_[ih]h_l0(?:_reverse)?)"
)
FRAME = 160  # Samples at 16 kHz in the 10 ms that everything is counted in.
LEAD = 10  # Frames the sound needs to settle; made, but not used.
FLOW = 24  # Frames around one that its shape depends on.
FADE, SEARCH = 4, 1  # Frames to blend pieces over, and to look for the best place in.


def stop(message):
    sys.exit(f"error: {message}")


def prepare():
    """Runs this script again where ONNX Runtime is available."""
    place = WORK / "python"
    python = place / "bin" / "python"
    if Path(sys.prefix) == place:
        return
    if not (place / "ready").exists():
        print("Preparing ONNX Runtime…", flush=True)
        venv.create(place, clear=True, with_pip=True)
        done = subprocess.run([python, "-m", "pip", "install", "--quiet",
                               "--disable-pip-version-check", "--only-binary", ":all:", *PACKAGES])
        if done.returncode != 0:
            stop("ONNX Runtime could not be installed (see above)")
        (place / "ready").touch()
    os.execv(python, [str(python), str(Path(__file__).resolve()), *sys.argv[1:]])


def download(model):
    name, checksum = model
    path = WORK / "models" / name.replace("/", "-")
    if path.exists():
        return path
    path.parent.mkdir(parents=True, exist_ok=True)
    part, digest, done = path.with_suffix(".part"), hashlib.sha256(), 0
    with urllib.request.urlopen(MODELS + name) as reply, open(part, "wb") as file:
        total = int(reply.headers.get("Content-Length") or 0)
        while block := reply.read(1 << 20):
            file.write(block)
            digest.update(block)
            done += len(block)
            print(f"\r{name}: {done >> 20} / {total >> 20} MB", end="", flush=True)
    print()
    if digest.hexdigest() != checksum:
        part.unlink()
        stop(f"{name} arrived damaged; run this again")
    part.rename(path)
    return path


# ---------------------------------------------------------------- model files


class Nothing:
    """Stands in for everything in a model file that is not a number or a name."""

    def __init__(self, *_, **__):
        pass

    def __call__(self, *_, **__):
        return Nothing()

    def __setstate__(self, _):
        pass

    def __setitem__(self, *_):
        pass


class Weights(pickle.Unpickler):
    """Reads the weights in a PyTorch file. Runs nothing that is in it."""

    KINDS = {"HalfStorage": "<f2", "FloatStorage": "<f4", "DoubleStorage": "<f8",
             "LongStorage": "<i8", "IntStorage": "<i4"}

    def __init__(self, file, storage):
        super().__init__(file)
        self.storage = storage

    def find_class(self, module, name):
        if (module, name) == ("collections", "OrderedDict"):
            return dict
        if module == "torch._utils" and name in ("_rebuild_tensor_v2", "_rebuild_tensor"):
            return self.tensor
        if module == "torch._utils" and name == "_rebuild_parameter":
            return lambda data, *_: data
        if module == "torch" and name in self.KINDS:
            return self.KINDS[name]
        return Nothing

    def persistent_load(self, what):
        kind, key = what[1], what[2]
        return (str(key), kind) if isinstance(kind, str) else Nothing()

    def tensor(self, place, offset, size, stride, *_):
        if not isinstance(place, tuple):
            return Nothing()
        return lambda: self.read(place, offset, size, stride)

    def read(self, place, offset, size, stride):
        import numpy as np

        values = np.frombuffer(self.storage(*place), place[1])[offset:]
        last = sum((n - 1) * s for n, s in zip(size, stride))
        if 0 in size or any(s < 0 for s in stride) or last >= len(values):
            stop("the model file is damaged")
        strides = [s * values.itemsize for s in stride]
        return np.lib.stride_tricks.as_strided(values, size, strides).astype("<f4")


def load(path):
    """Returns what is in a PyTorch file. Weights are functions that read them."""
    if zipfile.is_zipfile(path):
        archive = zipfile.ZipFile(path)
        inner = [name for name in archive.namelist() if name.endswith("/data.pkl")]
        if not inner:
            stop(f"{path.name} is not a PyTorch model")
        folder = inner[0].removesuffix("data.pkl")
        with archive.open(inner[0]) as file:
            return Weights(file, lambda key, _: archive.read(f"{folder}data/{key}")).load()
    # The format from before 2020: the weights follow after the description.
    with open(path, "rb") as file:
        places = {}

        def storage(key, kind):
            start, count = places[key]
            with open(path, "rb") as again:
                again.seek(start)
                return again.read(count * int(kind[2]))

        kinds = {}

        class Old(Weights):
            def persistent_load(self, what):
                found = super().persistent_load(what)
                if isinstance(found, tuple):
                    kinds[found[0]] = found[1]
                return found

        try:
            if Old(file, storage).load() != 0x1950A86A20F9469CFC6C:
                stop(f"{path.name} is not a PyTorch model")
            Old(file, storage).load()
            Old(file, storage).load()
            model = Old(file, storage).load()
            for key in map(str, Old(file, storage).load()):
                count = struct.unpack("<q", file.read(8))[0]
                places[key] = (file.tell(), count)
                file.seek(count * int(kinds[key][2]), 1)
        except (pickle.UnpicklingError, EOFError, KeyError, struct.error):
            stop(f"{path.name} is not a PyTorch model")
        return model


def varint(number):
    out = bytearray()
    while number > 127:
        out.append(number & 127 | 128)
        number >>= 7
    return bytes(out) + bytes([number])


def field(number, content):
    return varint(number << 3 | 2) + varint(len(content)) + content


def names_in(graph):
    """The names of the weights a graph asks for: the dotted inputs of its steps."""
    found = set()
    for at in range(len(graph) - 1):
        if graph[at] == 10:  # An input, then its length.
            name = graph[at + 2 : at + 2 + graph[at + 1]]
            if WEIGHT.fullmatch(name):
                found.add(name.decode())
    return found


def fill(graph, weights, what):
    """Adds the weights to a graph. ONNX files may simply be joined together."""
    weights = {
        name.replace("parametrizations.weight.original0", "weight_g")
        .replace("parametrizations.weight.original1", "weight_v"): value
        for name, value in weights.items() if callable(value)
    }  # fmt: skip
    graph = (GRAPHS / f"{graph}.onnx").read_bytes()
    parts = []
    for name in sorted(names_in(graph)):
        if name not in weights:
            stop(f"{what} does not contain {name}")
        value = weights[name]()
        tensor = b"".join(varint(1 << 3) + varint(size) for size in value.shape)
        tensor += varint(2 << 3) + varint(1) + field(8, name.encode())
        parts.append(field(5, tensor + field(9, value.tobytes())))
    return graph + field(7, b"".join(parts))


def find_voice(path, index):
    """Puts the voice and its index into the folder with the results."""
    if not path.is_file():
        stop(f"{path} does not exist")
    if index and not index.is_file():
        stop(f"{index} does not exist")
    place = WORK / "voice"
    shutil.rmtree(place, ignore_errors=True)
    place.mkdir()
    voice, found = place / "voice.pth", place / "voice.index"
    if path.suffix.lower() == ".zip":
        with zipfile.ZipFile(path) as archive:
            def take(ending, target):
                names = [n for n in archive.namelist() if n.lower().endswith(ending)]
                # Some archives contain the training files, which are far larger.
                names.sort(key=lambda n: ("trained_" in n, archive.getinfo(n).file_size))
                if names:
                    with archive.open(names[0]) as source, open(target, "wb") as out:
                        shutil.copyfileobj(source, out)
                    print(f"using {names[0]}")

            take(".pth", voice)
            take(".index", found)
        if not voice.exists():
            stop(f"there is no .pth file in {path.name}")
    else:
        shutil.copyfile(path, voice)
        beside = [f for f in path.resolve().parent.glob("*.index") if "trained_" not in f.name]
        if not index and len(beside) == 1:
            index = beside[0]
    if index:
        shutil.copyfile(index, found)
        print(f"using {index.name}")
    return voice, found if found.exists() else None


def read_index(path, features):
    """Returns the examples in an index (FAISS, inverted lists of plain vectors)."""
    import numpy as np

    with open(path, "rb") as file:
        def take(layout):
            size = struct.calcsize("<" + layout)
            values = struct.unpack("<" + layout, file.read(size))
            return values if len(values) > 1 else values[0]

        def header():
            size, count, _, _, _, metric = take("iqqq?i")
            if metric > 1:
                take("f")
            return size, count

        try:
            if file.read(4) != b"IwFl":
                stop(f"{path.name} is not an index this can read")
            size, count = header()
            if size != features:
                stop(f"{path.name} belongs to another kind of voice")
            take("QQ")
            if file.read(4) not in (b"IxF2", b"IxFI", b"IxFl"):
                stop(f"{path.name} is not an index this can read")
            header()
            file.seek(take("Q") * 4, 1)
            kind = take("B")
            file.seek(take("Q") * 8, 1)
            if kind == 2:
                file.seek(take("Q") * 16, 1)
            if file.read(4) != b"ilar":
                stop(f"{path.name} is not an index this can read")
            lists, code = take("QQ")
            kind, length = file.read(4), take("Q")
            sizes = np.frombuffer(file.read(length * 8), "<u8").astype("i8")
            if kind == b"sprs":
                sizes = sizes.reshape(-1, 2)[:, 1]
            elif kind != b"full" or length != lists:
                stop(f"{path.name} is not an index this can read")
            if code != size * 4:
                stop(f"{path.name} is not an index this can read")
            parts = []
            for number in sizes:
                parts.append(np.frombuffer(file.read(int(number) * code), "<f4"))
                file.seek(int(number) * 8, 1)
            examples = np.concatenate(parts).reshape(-1, size)
        except (struct.error, ValueError):
            stop(f"{path.name} is damaged")
    if not len(examples):
        stop(f"{path.name} is empty (a file that starts with added_ is needed)")
    return examples


def nearest(feats, examples, squares):
    """What the voice itself sounded like when it said much the same."""
    import numpy as np

    apart = (feats**2).sum(1)[:, None] + squares - 2 * feats @ examples.T
    best = np.argpartition(apart, 8, 1)[:, :8] if len(examples) > 8 else np.argsort(apart, 1)
    weight = 1 / np.maximum(np.take_along_axis(apart, best, 1), 1e-3) ** 2
    weight /= weight.sum(1, keepdims=True)
    return (examples[best] * weight[..., None]).sum(1).astype("f4")


# ------------------------------------------------------------------- the voice


class Engine:
    """The three networks, on one device, for pieces of one size."""

    def __init__(self, device, models, rate, hop, features, read, shaped, made, heard):
        import onnxruntime as ort

        def session(model, **sizes):
            options = ort.SessionOptions()
            options.log_severity_level = 3
            for name, size in sizes.items():
                options.add_free_dimension_override_by_name(name, size)
            providers = ["CPUExecutionProvider"]
            if device == "graphics card":
                # Where there are two graphics cards, the fast one.
                fast = {"powerPreference": "high-performance"}
                providers.insert(0, ("WebGpuExecutionProvider", fast))
            return ort.InferenceSession(model, options, providers=providers)

        self.rate, self.hop, self.features = rate, hop, features
        self.read, self.shaped, self.made, self.heard = read, shaped, made, heard
        self.hubert = session(models["hubert"], samples=read * FRAME, read=read // 2 - 1)
        self.rmvpe = session(models["rmvpe"], read=heard)
        self.voice = session(models["voice"], read=read, shaped=shaped, made=made,
                             samples=made * hop)
        self.times = {"words": [], "pitch": [], "index": [], "voice": []}

    def timed(self, what, session, inputs):
        start = time.perf_counter()
        result = session.run(None, inputs)[0]
        self.times[what].append((time.perf_counter() - start) * 1000)
        return result


def mel_filters():
    """128 triangles from 30 to 8000 Hz, evenly spaced to the ear."""
    import numpy as np

    low, high = (2595 * math.log10(1 + hz / 700) for hz in (30, 8000))
    edges = 700 * (10 ** (np.linspace(low, high, 130) / 2595) - 1)
    bins = np.arange(513) * 16000 / 1024
    up = (bins[None] - edges[:-2, None]) / np.diff(edges)[:-1, None]
    down = (edges[2:, None] - bins[None]) / np.diff(edges)[1:, None]
    return np.maximum(0, np.minimum(up, down)) * (2 / (edges[2:] - edges[:-2]))[:, None]


def mel(audio, frames):
    import numpy as np

    padded = np.pad(audio, 512, mode="reflect")
    pieces = np.lib.stride_tricks.sliding_window_view(padded, 1024)[::FRAME][:frames]
    window = 0.5 - 0.5 * np.cos(2 * np.pi * np.arange(1024) / 1024)
    power = np.abs(np.fft.rfft(pieces * window, axis=1))
    return np.log(np.maximum(power @ mel_filters().T, 1e-5)).T[None].astype("f4")


def pitch_of(hidden):
    """Turns what RMVPE sees into Hz; 0 where there is no pitch."""
    import numpy as np

    best = hidden.argmax(1)
    cents = 20 * np.arange(-4, 364) + 1997.3794084376191
    cents[:4] = cents[-4:] = 0
    near = best[:, None] + np.arange(9)
    weight = np.take_along_axis(np.pad(hidden, ((0, 0), (4, 4))), near, 1)
    hz = 10 * 2 ** ((weight * cents[near]).sum(1) / weight.sum(1) / 1200)
    return np.where(hidden.max(1) > 0.03, hz, 0.0)


class Change:
    """One recording being changed, piece by piece."""

    def __init__(self, engine, audio, shift, plain=True, lively=None, index=None):
        """`plain`: sounds without a pitch, such as an s, do not get one.
        `lively`: the usual pitch, and how much further to move away from it."""
        import numpy as np

        self.engine, self.audio = engine, audio
        self.plain, self.lively, self.index = plain, lively, index
        if index is not None:
            self.squares = (index**2).sum(1)
        # Silence before the recording, so that the first piece has a past.
        self.before = engine.read
        self.padded = np.concatenate([np.zeros(self.before * FRAME, "f4"), audio])
        frames = len(self.padded) // FRAME + 1
        self.shift = 2 ** (shift / 12)
        self.f0 = np.zeros(frames)
        self.phase = np.zeros(frames + 1)
        # Noise belongs to a moment: pieces that overlap then agree.
        random = np.random.default_rng(1)
        self.rnd = random.standard_normal((192, frames), "f4")
        self.hiss = random.standard_normal((frames, engine.hop), "f4")

    def piece(self, end):
        """Makes the sound of the last `made` frames before frame `end`."""
        import numpy as np

        e = self.engine
        end += self.before
        heard = self.padded[(end - e.heard + 1) * FRAME : end * FRAME]
        hidden = e.timed("pitch", e.rmvpe, {"mel": mel(heard, e.heard)})[0]
        f0 = pitch_of(hidden)
        voiced = f0 > 0
        if not self.plain and voiced.any():
            where = np.arange(len(f0))
            f0 = np.interp(where, where[voiced], f0[voiced])
        if self.lively:
            usual, more = self.lively
            f0 = np.where(f0 > 0, usual * (np.maximum(f0, 1) / usual) ** more, 0)
        # The first and last frames hear only part of what they need.
        first = end - e.heard + 1 + 3
        self.f0[first:end] = f0[3:-1] * self.shift
        steps = self.f0[first:end] * e.hop / e.rate
        self.phase[first + 1 : end + 1] = self.phase[first] + np.cumsum(steps)

        past = self.padded[(end - e.read) * FRAME : end * FRAME][None]
        feats = e.timed("words", e.hubert, {"audio": past})
        feats = np.concatenate([feats, feats[:, -1:]], 1)
        if self.index is not None:
            # Only what is about to be heard; the search is the slow part.
            start, new = time.perf_counter(), e.made // 2 + 1
            found = feats.copy()
            found[0, -new:] = nearest(feats[0, -new:], self.index, self.squares)
            e.times["index"].append((time.perf_counter() - start) * 1000)
            share = np.where(self.f0[end - e.read : end] > 0, CLOSE, CLOSE * SPARED)
            feats = feats.repeat(2, 1) + (found - feats).repeat(2, 1) * share[None, :, None]
            feats = feats.astype("f4")
        else:
            feats = feats.repeat(2, 1)

        hz = self.f0[end - e.read : end]
        ear = 1127 * np.log(1 + hz / 700)
        low, high = (1127 * math.log(1 + edge / 700) for edge in (50, 1100))
        coarse = np.clip(np.rint((ear - low) * 254 / (high - low) + 1), 1, 255).astype("i8")

        made = slice(end - e.made, end)
        turn = np.arange(1, e.hop + 1) / e.rate
        turns = self.phase[made][:, None] % 1 + self.f0[made][:, None] * turn
        on = self.f0[made][:, None] > 0
        source = np.where(on, np.sin(2 * np.pi * turns) * 0.1, 0)
        source = source + self.hiss[made] * np.where(on, 0.003, 0.1 / 3)
        inputs = {
            "feats": feats, "pitch": coarse[None], "rnd": self.rnd[None, :, end - e.shaped : end],
            "source": source.reshape(1, 1, -1).astype("f4"), "marks": np.zeros((1, e.made), "f4"),
        }  # fmt: skip
        wanted = {i.name for i in e.voice.get_inputs()}
        return e.timed("voice", e.voice, {k: v for k, v in inputs.items() if k in wanted})[0, 0]


def join(held, sound, hop, block):
    """Blends a piece into the one before, where the two fit best."""
    import numpy as np

    fade, search = FADE * hop, SEARCH * hop
    at = 0
    if held is not None:
        places = np.lib.stride_tricks.sliding_window_view(sound[: fade + search], fade)
        fit = places @ held / np.sqrt((places * places).sum(1) + 1e-8)
        at = int(fit.argmax())
    sound = sound[at:].copy()
    if held is not None:
        rise = np.sin(0.5 * np.pi * np.linspace(0, 1, fade)) ** 2
        sound[:fade] = sound[:fade] * rise + held * (1 - rise)
    return sound[: block * hop], sound[block * hop : block * hop + fade]


def live(engine, audio, shift, block, ahead, **how):
    """Changes the recording at the speed it was spoken. Returns sound and times."""
    import numpy as np

    change, held, out, times = Change(engine, audio, shift, **how), None, [], []
    used = FADE + SEARCH + block + ahead
    begin = time.perf_counter()
    for end in range(block, len(audio) // FRAME + 1, block):
        wait = begin + end / 100 - time.perf_counter()
        if wait > 0:
            time.sleep(wait)
        start = time.perf_counter()
        sound = change.piece(end)
        sound = sound[(engine.made - used) * engine.hop : (engine.made - ahead) * engine.hop]
        sound, held = join(held, sound, engine.hop, block)
        out.append(sound)
        times.append((time.perf_counter() - start) * 1000)
    return np.concatenate(out), times


# ------------------------------------------------------------------- recordings


def recording(given):
    """Returns the speech as samples at 16 kHz."""
    import numpy as np

    path = WORK / "results" / "original.wav"
    if given:
        if not given.is_file():
            stop(f"{given} does not exist")
        if not shutil.which("ffmpeg"):
            stop("--input needs ffmpeg")
        done = subprocess.run(["ffmpeg", "-loglevel", "error", "-y", "-i", str(given), "-ar",
                               "16000", "-ac", "1", "-c:a", "pcm_s16le", str(path)])
        if done.returncode != 0:
            stop("ffmpeg failed (see above)")
    else:
        if not shutil.which("pw-record"):
            stop("pw-record is not installed; use --input")
        input(f"Press Enter, then talk normally for {SECONDS} seconds. ")
        process = subprocess.Popen(
            ["pw-record", "--rate", "16000", "--channels", "1", "--format", "s16", str(path)]
        )
        try:
            process.wait(SECONDS + 0.5)
            stop("the recording ended early")
        except subprocess.TimeoutExpired:
            process.send_signal(2)
            process.wait()
        print("Thank you.")
    with wave.open(str(path), "rb") as file:
        samples = np.frombuffer(file.readframes(file.getnframes()), "<i2")
    if len(samples) < 16000 * 3:
        stop("that is too short; three seconds are the least")
    if abs(samples.astype("i4")).max() < 300:
        stop("the recording is silent; is the right microphone the default?")
    # Whole pieces of 320 ms, which is what the pitch network works in.
    samples = samples[: 16000 * 30]
    return (samples[: len(samples) // 5120 * 5120] / 32768).astype("f4")


def save(name, sound, rate):
    with wave.open(str(WORK / "results" / f"{name}.wav"), "wb") as out:
        out.setnchannels(1)
        out.setsampwidth(2)
        out.setframerate(rate)
        out.writeframes((sound.clip(-1, 1) * 32767).astype("<i2").tobytes())


def typical(values):
    return statistics.median(values) if values else 0


# ------------------------------------------------------------------------ main


def main():
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("voice", type=Path, nargs="?", help="an RVC voice, .pth or .zip")
    parser.add_argument("--pitch", type=float, default=0, help="semitones up (or down, if negative)")
    parser.add_argument("--index", type=Path, help="the .index file that belongs to the voice")
    parser.add_argument("--input", type=Path, help="a recording of speech instead of the microphone")
    parser.add_argument("--delete", action="store_true", help=f"delete {WORK} and stop")
    options = parser.parse_args()
    if options.delete:
        shutil.rmtree(WORK, ignore_errors=True)
        print(f"deleted {WORK}")
        return
    if not options.voice:
        parser.error("which voice? Give an RVC .pth file")
    if not (GRAPHS / "rmvpe.onnx").exists():
        stop(f"{GRAPHS} is missing; run this from Transmogrify's own folder")
    WORK.mkdir(parents=True, exist_ok=True)
    prepare()
    import numpy as np

    results = WORK / "results"
    results.mkdir(parents=True, exist_ok=True)
    voice, index = find_voice(options.voice, options.index)
    model = load(voice)
    if not isinstance(model, dict) or "config" not in model or "weight" not in model:
        stop(f"{options.voice.name} is not a finished RVC voice (a training checkpoint?)")
    version = 1 if model.get("version", "v1") == "v1" else 2
    rate, pitched = model["config"][-1], int(model.get("f0", 1))
    rate = {"32k": 32000, "40k": 40000, "48k": 48000}.get(rate, rate)
    shape = f"v{version}-{int(rate) // 1000}k"
    if STEPS.get(shape) != tuple(model["config"][12]):
        stop(f"this kind of voice is not known yet: {shape}, {model['config'][12]}")
    hop, features = math.prod(STEPS[shape]), 256 if version == 1 else 768
    report = [f"{options.voice.name}: RVC v{version}, {rate} Hz, "
              f"{'with' if pitched else 'without'} pitch, {options.pitch:+g} semitones"]
    for name in ("info", "epoch", "step", "embedder_model", "vocoder", "dataset_length"):
        if isinstance(model.get(name), (str, int, float)):
            report.append(f"  {name}: {str(model[name])[:100]}")
    examples = read_index(index, features) if index else None
    report.append(f"  index: {len(examples)} examples" if index else "  index: none found")
    print("\n".join(report))
    if model.get("vocoder") not in (None, "HiFi-GAN"):
        stop(f"voices made with {model['vocoder']} are not known yet")

    hubert, rmvpe = load(download(HUBERT)), load(download(RMVPE))
    models = {
        "hubert": fill(f"hubert-v{version}", hubert, "the HuBERT model"),
        "rmvpe": fill("rmvpe", rmvpe, "the RMVPE model"),
        "voice": fill(f"voice-{shape}" + ("" if pitched else "-flat"), model["weight"], "this voice"),
    }

    def engine(read, shaped, made, heard):
        return Engine("graphics card", models, rate, hop, features, read, shaped, made, heard)

    audio = recording(options.input)
    for old in results.glob("*.wav"):
        if old.name != "original.wav":
            old.unlink()
    frames = len(audio) // FRAME
    print("\nChanging the recording…", flush=True)
    whole = engine(frames, frames, frames, frames)

    def change(name, shift, **how):
        task = Change(whole, audio, shift, **how)
        save(name, task.piece(frames), rate)
        return task.f0[task.f0 > 0]

    spoken = change("1-as-last-time", options.pitch, plain=False)
    spoken = change("2-no-buzz", options.pitch) / 2 ** (options.pitch / 12)
    how = {}
    if len(spoken):
        usual = float(np.median(spoken))
        low, high = np.percentile(spoken, [10, 90])
        report.append(f"  your pitch: usually {usual:.0f} Hz, mostly {low:.0f} to {high:.0f} Hz")
        how["lively"] = (usual, LIVELY)
        change("3-no-buzz-livelier", options.pitch, **how)
    if index:
        change("4-no-buzz-index", options.pitch, index=examples)
        how["index"] = examples
        change("5-no-buzz-livelier-index", options.pitch, **how)
    for more in (-4, 4, 8, 12):
        change(f"pitch{options.pitch + more:+g}", options.pitch + more, **how)
    del whole

    report.append("\nLive, with everything above:")
    report.append("  piece  ahead   typical   slow (1 in 20)    too late     total delay"
                  "     (words + pitch + index + voice)")
    for block_ms, ahead_ms in SIZES:
        block, ahead = block_ms // 10, ahead_ms // 10
        made = LEAD + FADE + SEARCH + block + ahead
        parts = engine(250, made + FLOW, made, 64)
        live(parts, audio[: 5120 * 2], options.pitch, block, ahead, **how)  # Prepares the card.
        for times in parts.times.values():
            times.clear()
        sound, times = live(parts, audio, options.pitch, block, ahead, **how)
        save(f"live-{block_ms}-{ahead_ms}", sound, rate)
        late = sum(took > block_ms for took in times)
        slow = sorted(times)[len(times) * 95 // 100]
        total = block_ms + ahead_ms + (FADE + SEARCH) * 10 + slow
        split = " + ".join(f"{typical(part):.0f}" for part in parts.times.values())
        report.append(
            f"  {block_ms:3} ms  {ahead_ms:3} ms  {typical(times):4.0f} ms  {slow:12.0f} ms"
            f"  {late:4} of {len(times):3}"
            f"  {f'{total:8.0f} ms    ' if slow < block_ms else 'does not keep up'}     ({split})"
        )
        del parts
    text = "\n".join(report)
    (results / "report.txt").write_text(text + "\n")
    print(f"\n{text}\n\nRecordings and this report: {results}")


if __name__ == "__main__":
    main()
