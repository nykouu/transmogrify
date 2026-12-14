# Transmogrify

Speak in another voice. Transmogrify listens to your microphone and publishes
a virtual microphone that other apps (Discord, VRChat, OBS) can use.

**Status: early development.** The virtual microphone can carry your real
voice ("Passthrough") or a transformed one: your speech is transcribed and
spoken again by a voice model, all on your own machine. Presets, voice
creation, settings and OSC come next; see the design doc for the roadmap.

- App ID: `io.github.nykouu.Transmogrify`
- Licence: GPL-3.0-or-later (see `COPYING`)

## Layout

| Path | What it is |
| --- | --- |
| `crates/transmogrify-core` | The engine, with no UI code: PipeWire audio, speech recognition, voice backends and the pipeline that joins them |
| `crates/transmogrify` | The libadwaita app |
| `crates/transmogrify-bench` | Latency benchmark: runs recorded clips through the pipeline |
| `scripts/` | `fetch-models.sh` downloads the models; `install-local.sh` installs the app into `~/.local` |
| `po/` | Translations (gettext domain `transmogrify`) |
| `data/` | Desktop entry, icon and the `.voicepreset` file type |

## Building

Needs Rust, GTK 4.14+, libadwaita 1.5+, PipeWire 1.0+ and clang (for the
PipeWire bindings). On Arch or CachyOS:

```sh
sudo pacman -S --needed rust gtk4 libadwaita pipewire clang pkgconf
```

Then run:

```sh
cargo run --release -p transmogrify
```

To add it to your app launcher (and register `.voicepreset` files), run
`scripts/install-local.sh`; `--remove` undoes it.

On first start the app offers to download its models (about 540 MB, kept in
`~/.local/share/transmogrify/models`). `scripts/fetch-models.sh` does the
same from a terminal.

The first build also downloads the prebuilt sherpa-onnx library (about
25 MB) that runs the models.

## Trying it

1. Start the app. The Microphone meter should move when you talk.
2. In another app, pick **Transmogrify Mic** as the input device. The second
   meter and the ring follow what that app receives.
3. Click the big icon (or press `Ctrl+T`) to switch between your real voice
   (yellow ring, "Passthrough") and the transformed voice (blue ring). The
   transcript shows what was heard, and the line under the meters shows the
   delay from the end of your words to the start of the voice.
4. Type in the box at the bottom and press Enter to speak text with the
   active voice (it works in Passthrough too, mixed with your own voice).
5. The **Presets** tab lists your voices. **New Voice** (`Ctrl+N`) makes one
   from a recording (record in the app or pick a WAV file) or from one of the
   built-in voices. Right-click a voice to change its picture, export it or
   delete it. Exported voices are single `.voicepreset` files; import one from
   the menu, by dropping it on the window, or by opening it with the app.
6. The headphones button plays the transformed voice on your own speakers
   too. Use headphones, or the microphone will hear it.
7. `Ctrl+M` mutes, `Ctrl+Q` quits. Closing the window keeps the virtual
   microphone running; launch the app again to bring the window back.

**Preferences** (`Ctrl+,`) has the microphone choice, Light Mode (faster,
slightly rougher built-in voices), OSC, and what happens if the voice fails
while live: go silent (default) or fall back to your real voice.

Presets are folders in `~/.local/share/transmogrify/presets`; settings are in
`~/.config/transmogrify/settings.toml`.

A few things can be overridden with environment variables:

| Variable | Meaning |
| --- | --- |
| `TRANSMOGRIFY_VOICE` | Model of the Default Voice: `pocket` (default) or `supertonic` (faster) |
| `TRANSMOGRIFY_SAMPLE` | A WAV file for the Default Voice to imitate (`pocket` only) |
| `TRANSMOGRIFY_SPEAKER` | Speaker number of the Default Voice (`supertonic` only) |
| `TRANSMOGRIFY_INPUT` | PipeWire node name of the microphone to use, overriding Preferences |
| `TRANSMOGRIFY_MODELS` | A different models folder |
| `TRANSMOGRIFY_PRESETS` | A different presets folder |

```sh
TRANSMOGRIFY_VOICE=supertonic TRANSMOGRIFY_SPEAKER=3 cargo run --release -p transmogrify
TRANSMOGRIFY_SAMPLE=~/my-character.wav cargo run --release -p transmogrify
```

## OSC

Turn it on in Preferences › OSC. By default Transmogrify listens on UDP port
9010 and sends to 127.0.0.1:9011.

| Send to Transmogrify | Argument | Effect |
| --- | --- | --- |
| `/transmogrify/preset` | int (0 = Default Voice, 1 = first preset) or a name | Switch voice |
| `/transmogrify/mute` | bool, or nothing to toggle | Mute |
| `/transmogrify/source` | `"voice"` / `"real"`, bool, or nothing to toggle | Transformed or real voice |
| `/transmogrify/say` | string | Speak the text |

| Transmogrify sends | Argument |
| --- | --- |
| `/transmogrify/transcript` | string, for each recognized or typed phrase |
| `/transmogrify/speaking` | bool, when the virtual microphone starts or stops carrying sound |
| `/transmogrify/preset` | string, the active voice |
| `/transmogrify/source` | `"voice"` or `"real"` |
| `/transmogrify/muted` | bool |

The **VRChat** profile is optional. It switches to VRChat's ports (listen on
9001, send to 9000), silences the microphone while you are muted in game,
shows speech in the chatbox (can be turned off), and switches voices from an
Int avatar parameter named `TransmogrifyPreset`. Only one program can listen
on port 9001, so it cannot run beside another VRChat OSC tool yet.

## Measuring latency

`transmogrify-bench` runs WAV recordings of speech through recognition and
a voice, without PipeWire or the UI, and prints the delay per phrase:

```sh
cargo run --release -p transmogrify-bench -- recordings/*.wav
cargo run --release -p transmogrify-bench -- --voice supertonic --csv out.csv --save heard/ clip.wav
```

`--save` writes each synthesized phrase as a WAV file so the voice can be
listened to. `--help` lists the options.

## Models and their licences

Models are downloaded, not bundled. Check each licence before
redistributing a model with the app.

| Model | Used for | Licence |
| --- | --- | --- |
| Streaming Zipformer (English, 2023-06-26) | Speech recognition | Apache-2.0 |
| Kyutai Pocket TTS | Voice cloning on the CPU | Weights CC-BY-4.0 |
| Supertonic 3 | Built-in voices | Weights OpenRAIL-M |

## Translations

Every user-visible string goes through `tr()` in `crates/transmogrify/src/i18n.rs`.
Source files with strings are listed in `po/POTFILES.in`. To refresh the
template (gettext 0.24 or newer understands Rust):

```sh
xgettext --language=Rust --keyword=tr --from-code=UTF-8 \
  --files-from=po/POTFILES.in --output=po/transmogrify.pot
```
