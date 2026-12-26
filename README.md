# Transmogrify

Speak in another voice. Transmogrify listens to your microphone and publishes
a virtual microphone that other apps (Discord, VRChat, OBS) can use.

**Status: early development.** The virtual microphone can carry your real
voice ("Passthrough") or a transformed one: your speech is transcribed and
spoken again by a voice model, all on your own machine. A chain of filters
and plugins cleans up the microphone first.

- App ID: `io.github.nykouu.Transmogrify`
- Licence: GPL-3.0-or-later (see `COPYING`)

## Layout

| Path | What it is |
| --- | --- |
| `crates/transmogrify-core` | The engine, with no UI code: PipeWire audio, microphone filters, speech recognition, voice backends and the pipeline that joins them |
| `crates/transmogrify` | The libadwaita app |
| `crates/transmogrify-plugins` | Loads CLAP, LV2, VST 3 and VST 2 plugins, each in its own process |
| `crates/transmogrify-bench` | Latency benchmark: runs recorded clips through the pipeline |
| `scripts/` | `fetch-models.sh` downloads the models; `install-local.sh` installs the app into `~/.local` |
| `po/` | Translations (gettext domain `transmogrify`) |
| `packaging/`, `.github/` | Packages for each distribution, and the workflows that build and release them |
| `data/` | Desktop entry, icon and the `.voicepreset` file type |

## Installing

[Releases](https://github.com/nykouu/transmogrify/releases) have packages for
Arch, Ubuntu 24.04+, Debian 13+, Fedora 43+ and openSUSE Tumbleweed, and a
Flatpak and an AppImage for everything else. The Flatpak cannot use yabridge.
`packaging/README.md` describes how they are made.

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

LV2 plugins also need the `lilv` library when the app runs (`sudo pacman -S
lilv`); the other plugin formats need nothing extra.

To add it to your app launcher (and register `.voicepreset` files), run
`scripts/install-local.sh`; `--remove` undoes it.

On first start the app offers to download the models its microphone filters
need (about 90 MB, kept in `~/.local/share/transmogrify/models`). The speech
and voice models (about 1.6 GB in all) are offered once you pick a voice.
`scripts/fetch-models.sh` gets everything from a terminal.

The first build also downloads the prebuilt sherpa-onnx library (about
25 MB) that runs the models.

### Voices on the graphics card

Voices made from recordings sound more natural, and answer sooner, with
Qwen3-TTS on a graphics card (NVIDIA or AMD, through Vulkan; about 3.5 GB of
its memory). Download the model in **Preferences → Audio**. If you built the
app yourself, run `scripts/build-qwen.sh` once before that and restart the
app; packages newer than 0.2.0 have the library in them. Cloned voices and the Default Voice then use it; to
choose for one voice, right-click it and pick **Edit…**. If the graphics card
fails, the processor takes over. `scripts/spike-qwen.py` measures its speed.

### RVC voices

An RVC voice (a `.pth` file) changes your voice while you speak, instead of
repeating what you said. The delay is about 0.2 seconds, and laughing,
singing and any language work. It needs a graphics card that can use Vulkan.

Choose **New Voice → RVC Voice**. The first time, this downloads what all RVC
voices need (about 400 MB). Then pick the voice, and its `.index` file if it
has one.

- **Pitch** matters most. Voices sound rough far from the pitch they were made
  with: try 12 if the voice is much higher than yours, −12 if much lower.
- **Expression** is how much the pitch moves compared to yours.
- **Edit…** on the voice's card has more:
  - **Automatic Pitch** moves your usual pitch (over the last few seconds) to
    a **Target Pitch** in Hz, so the voice sits where it sounds best whoever
    speaks; **Pitch** then counts from the target.
  - **Index Strength** is how much the voice's index shapes the sound (70 %
    by default): more sounds closer to the voice, less is clearer.
  - **Consonant Protection** uses less of the index for sounds like s, f and
    t, which keeps them clear (67 % by default).
  - **Follow My Volume** makes the voice louder and quieter as you are,
    syllable by syllable, while it keeps its own usual loudness.
- Switching back to one of the last three RVC voices you used is immediate.
- While an RVC voice is active, speech recognition is not used, so there is no
  transcript, and typed text and quick phrases cannot be spoken. Speech
  recognition and the last voice that speaks words are loaded the first time
  you use one, and then stay, so switching between an RVC voice and any
  other kind is quick too; the RVC voice stays loaded the same way.

Voices made with RVC v1 and v2, and with Applio (its HiFi-GAN vocoder), work.
Nothing in a voice file is ever run. `scripts/spike-rvc.py` compares settings
for a voice, and `scripts/make-rvc-graphs.py` writes the networks in
`crates/transmogrify-core/rvc`.

### UTAU voices

A UTAU voicebank sings what you say: speech recognition finds the words, and
the voicebank sings them with the melody and timing of your own voice. Typed
text is sung too, with a speaking melody. Like cloned voices, it answers when
you pause.

Choose **New Voice → UTAU Voicebank**, then the voicebank's folder or the
`.zip` it came in. Its name and picture are filled in from the voicebank.

- Japanese voicebanks (CV, VCV and CVVC, in kana or romaji) and English
  ARPAsing ones work. Speak English: a Japanese voicebank sings it the way
  Japanese would borrow it ("hello" becomes "ha ro"). English VCCV voicebanks
  do not work yet.
- **Pitch** is in semitones above the voicebank's own voice, and
  **Expression** is how much the pitch moves compared to yours.
- Voicebanks with several pitches, `prefix.map` and OpenUtau's
  `character.yaml` work, and so do older ones with Shift-JIS names.
- Check each voicebank's terms: many allow only personal, noncommercial use.

DiffSinger voicebanks, the neural ones OpenUtau sings with, are added the same
way and sung the same way: your words, timing and melody, given to the
voicebank's networks as phonemes, phoneme lengths and a pitch curve.

- English voicebanks sing English; Japanese ones sing it as Japanese would.
  Where the voicebank has a duration model, it decides how long each sound in
  a word lasts, and the words keep the times you said them at. Breath and
  tension come from its variance model.
- Many voicebanks don't bring their vocoder, the network that turns what they
  sing into sound: they name one that OpenUtau installs separately from a
  `.oudep` file, such as `pc_nsf_hifigan`. Vocoders already installed for
  OpenUtau are found. Otherwise the app asks for the `.oudep` file, which
  you download from
  [OpenUtau's list of vocoders](https://github.com/xunmengshe/OpenUtau/wiki/Vocoders),
  and keeps it for other voicebanks. Like OpenUtau, a voicebank naming an
  older vocoder that isn't installed gets the universal `pc_nsf_hifigan`,
  if it fits. The vocoder is copied into the voice, so exported voices
  include it. OpenVPI's vocoders, `pc_nsf_hifigan` among them, are for
  noncommercial use only (CC BY-NC-SA 4.0).
- It runs on the ONNX Runtime that RVC voices download, so set those up
  first. The networks run on the processor, in a process of their own; a
  sentence takes a second or two.
  `TRANSMOGRIFY_DIFFSINGER=graphics` tries the graphics card instead.
- **Pitch** is in semitones above 220 Hz, the middle of most voicebanks'
  range.
  The voicebank is copied into the voice, and exported voices include it.

### Classic voices

Retro computer voices, made on the processor as you speak, with nothing to
download. Choose **New Voice → Classic Voice**:

- **SharpVox**, a formant voice in the manner of DECtalk: Paul, Harry, Frank,
  Dennis, Betty, Ursula, Wendy, Rita, Kit, Chris and Pirate.
- **Whackintalk**, a recreation of the classic MacinTalk voices: Fred, Ralph,
  Junior, Kathy, Princess, Albert, Zarvox, Trinoids, Whisper, Bahh, Deranged,
  Bubbles, Hysterical, and the singing Bells, Cellos, Good News, Bad News and
  Pipe Organ.
- **TI LPC**, the sound of Texas Instruments' speech chips: the TMS5100 of
  the 1978 Speak & Spell, the TMS5110A, and the TMS5220 of the TI-99/4A and
  arcade games. SharpVox's speech is analysed into the chip's 25 ms frames,
  rounded to the chip's own tables and played through an emulation of the
  chip at 8 kHz.

TI LPC can also **change your voice live**, like an RVC voice: turn on
**Change My Voice Live** and the chip says what you say, as you say it,
with your own pitch moved by **Pitch** and no speech recognition between.
It is about 75 ms behind you. The room's steady noise is left out, and if
the chip clips it speaks a step quieter for a while.

**Pitch** moves the voice up or down in semitones; speed is in the voice's
settings. In typed text, each engine's own commands work: `[:rate 250]` or
`[:voice betty]` for SharpVox and TI LPC, `[[rate 250]]`, `[[pbas 150]]` or
`[[emph +]]` for Whackintalk.

None is the original: SharpVox is a new synthesizer built from the
published research, Whackintalk rebuilds MacinTalk's method, and TI LPC makes
new speech for the chips rather than playing their recorded words, so all
sound close rather than identical. See `THIRD_PARTY_NOTICES.md`.

### Online voices

Voices of online services speak instead of a model on your computer, with
your own account: **ElevenLabs**, **Microsoft Azure** AI Speech, **Amazon
Polly**, **Google Cloud** Text-to-Speech and **Uberduck** need a key, and
**TikTok** needs none. What you say and type is sent to the service, which may
charge for it.

Choose **New Voice → Online Voice**, pick the service, fill in its key and
press **Find Voices**. A key that works is kept in the system keyring (GNOME
Keyring or KWallet), never in the settings or in exported voices; edit the
voice to change or remove it.

- **Azure**: the key and region (such as `eastus`) of a Speech resource.
- **Polly**: the access key of an IAM user allowed to use Polly, and a region.
  The best engine a voice has is used: generative, then neural, then standard.
- **Google Cloud**: an API key allowed to use the Text-to-Speech API.
- **ElevenLabs**: the voices in your library, made with Flash v2.5 by default
  (the quickest); Turbo v2.5 and Multilingual v2 can be chosen. The sound is
  played as it arrives.
- **Uberduck**: its API needs a paid plan.
- **TikTok** has no API: its voices come through
  [Weilbyte's relay](https://github.com/Weilbyte/tiktok-tts), run by someone
  else, which can stop working at any time. You can give the address of a
  relay of your own.

Speech recognition still runs on your computer, so the speech models are
needed too.

### Speaking another language

A voice that speaks words (not RVC voices or your own voice) can translate
what you say and type before speaking it: edit the voice and choose
**Translate Into** and **Translated By**. Each phrase is sent to the service
you choose, which adds a moment before the voice answers:

- **DeepL**: an API key; free keys (ending in `:fx`) are recognised.
- **Google Cloud**: an API key allowed to use the Cloud Translation API.
- **Microsoft Azure**: the key of a Translator resource, and its region unless
  it is global.
- **LibreTranslate**: libretranslate.com with a key, or the address of a
  server of your own, which may need none.
- **MyMemory**: free with no key, a few thousand words a day; an email
  address allows more.

Keys are kept in the keyring like those of online voices. The voice has to
speak the language: cloned voices do with Qwen3-TTS (Chinese, English,
French, German, Italian, Japanese, Korean, Portuguese, Russian and Spanish),
online voices when you pick one of the service that speaks it (ElevenLabs'
voices speak any). Built-in, UTAU and classic voices speak English. If a
phrase cannot be translated, it is spoken as you said it.

## Trying it

1. Start the app. The Microphone meter should move when you talk.
2. In another app, pick **Transmogrify Mic** as the input device. The second
   meter and the ring follow what that app receives.
3. The app starts on **None**: your real voice with the Processing filters,
   the soundboard and music. Speech recognition and the voice models are not
   loaded, which saves over a gigabyte of memory.
4. Pick a voice in the **Presets** tab. **New Voice** (`Ctrl+N`) makes one
   from a recording (record in the app or pick a WAV file) or from one of the
   built-in voices. Right-click a voice to change its picture, export it or
   delete it. Exported voices are single `.voicepreset` files; import one from
   the menu, by dropping it on the window, or by opening it with the app.
5. Click the big icon (or press `Ctrl+T`) to switch between your real voice
   (yellow ring, "Passthrough") and the transformed voice (blue ring). The
   transcript shows what was heard, and the line under the meters shows the
   delay from the end of your words to the start of the voice. In Passthrough
   your speech is not recognized, so there is no transcript; the voice stays
   loaded so that switching back is instant.
6. Type in the box at the bottom and press Enter to speak text with the
   active voice (it works in Passthrough too, mixed with your own voice). The
   bookmark button beside it keeps **quick phrases** to speak with one click.
7. The headphones button lets you hear what others hear: the transformed
   voice, or your real one in Passthrough. Use headphones, or the microphone
   will pick it up again.
8. `Ctrl+M` mutes, `Ctrl+Q` quits. Closing the window keeps the virtual
   microphone running; launch the app again, or click the tray icon, to bring
   the window back.

Cloned, built-in and online voices have a **Pitch** too, in **Edit…** on
their card: the voice is moved up or down after it has spoken a sentence, so
it starts a little later.

Quiet microphones are made louder for speech recognition, as far as their
noise allows, and short words the voice detector misses are still heard if
they stand out from the noise. When what you said so far stops halfway, on
"or", "the", "I'm" or a comma, it waits almost a second longer for the rest
before speaking it. If phrases are still cut off while you hesitate, make the
pause that ends a sentence longer in Preferences.

Names, places and game terms that come out wrong ("Kosi" for "Kousei",
"Dustball" for "Dustbowl") go in **Words to Listen For** in Preferences, one
per line, written exactly as they should appear. Speech recognition then
listens for them, and words heard that sound like one of them, but are not
common English words, are written as it. In a test of ten sentences with
eleven such words, two were written right before and all eleven after, while
ordinary sentences came out the same. While there are words to listen for,
recognition takes a little longer (about 0.25 s more per sentence on a
two-core CPU), and the first word added reloads the speech model, which takes
a few seconds. The voice still says
them as it would have; how it says them is not changed.

**Preferences** (`Ctrl+,`) has start at login, the tray icon, the microphone
choice, how long a pause ends a sentence, words to listen for, Light Mode (faster, slightly rougher
built-in voices), OSC, and what happens if the voice fails
while live: go silent (default) or fall back to your real voice.

### Starting with the computer

In Preferences › General, **Start at Login** adds the app to your session's
autostart, and **Start in the Background** keeps its window closed then.
**Show Tray Icon** adds an icon with a menu to mute, switch voices and quit. The
tray needs a desktop that supports StatusNotifier icons: KDE Plasma does, and
GNOME does with the AppIndicator extension.

### Processing

The **Processing** tab cleans up the microphone before anything else uses it:
recognition, your real voice in Passthrough, and recordings for new voices. It
replaces a separate Easy Effects chain. Do not run both on the same microphone.

Choose a **Starting Point**, then change what you like:

| Starting point | For |
| --- | --- |
| Clean Voice (default) | Most microphones: only removes noise |
| Noisy Room | Fans, keyboards and rumble, and a steady volume |
| People Around Me | Others talking nearby: keeps only your voice |
| Broadcast | A full, even sound |

Changing a filter turns it into your own **Custom** combination, which is kept
when you try another starting point. To hear the result, turn on the headphones
button while in Passthrough; it also works while muted. Filters run from top to
bottom. Each has one or two main settings, with the rest under Advanced.

| Filter | What it does |
| --- | --- |
| Noise Suppression | Removes noise; Strong also removes voices much quieter than yours |
| Voice Lock | Keeps one voice and removes the others |
| Noise Gate | Silence while you are not talking; Set for Me measures your room |
| Compressor, Auto Volume, Limiter | Even out loud and quiet |
| Tone, De-Esser, Rumble Filter | Bass, clarity and treble; softer “s” sounds; no low rumble |

Voice Lock works best with a recording of your voice: open it and press
Record. Without one it locks onto the first voice it hears. It can let another
voice through while you are silent if that voice is nearly as loud as yours, so
keep the microphone close.

### Sounds and background music

The **Sounds** tab has a soundboard and a music track. Both are mixed into the
virtual microphone, in Passthrough and with a transformed voice.

- **Add** audio files (WAV, MP3, Ogg Vorbis, FLAC, M4A) or drop them on the tab.
  Click a sound to play it; clicking again plays it again over itself. Middle-click it to stop it. Right-click it to rename it,
  change its volume or remove it.
- **Background Music** plays a file under your voice, over and over if **Loop**
  is on. Each voice, and None, has its own music and volume: while music plays, switching
  voices switches the music too. It stays on in Passthrough until you pause it.
- You hear the music yourself only while monitoring (the headphones button) is
  on. Sounds are heard without it too, unless **Hear Sounds Yourself** is off.
  Use headphones, or the microphone will pick them up.
- Mute silences sounds and music for others, but not for you.

Sounds are copied to `~/.local/share/transmogrify/sounds`, and music to the
folder of its voice. Exported voices do not include music.

### Plugins

**Add** also lists the LV2, VST 3, CLAP and VST 2 plugins in the usual folders.
Windows plugins work through [yabridge](https://github.com/robbert-vdh/yabridge):
run `yabridgectl sync` and they appear in the list. Plugins for instruments and
other things without an audio input are left out.

Every plugin runs in its own process. If one crashes, your microphone carries
on without it and the app offers to restart it. LV2 plugins show their settings
as sliders only; the others can also open their own window.

`transmogrify --list-plugins` prints every plugin it finds.

The chain is saved in `~/.config/transmogrify/processing.toml`.

### Getting a voice to sound right

Cloned voices copy everything about the sample, so use 5 to 10 seconds of one
person speaking at a normal pace, without music or other voices. Longer
recordings are fine: the best stretch is picked, trimmed and, if it is noisy,
cleaned. English samples work best.

Presets are folders in `~/.local/share/transmogrify/presets`; settings are in
`~/.config/transmogrify/settings.toml`.

A few things can be overridden with environment variables:

| Variable | Meaning |
| --- | --- |
| `TRANSMOGRIFY_VOICE` | Model of the Default Voice: `qwen` (default if installed), `zipvoice` (default otherwise), `pocket` or `supertonic` (faster) |
| `TRANSMOGRIFY_SAMPLE` | A WAV file for the Default Voice to imitate (`zipvoice` and `pocket`) |
| `TRANSMOGRIFY_SPEAKER` | Speaker number of the Default Voice (`supertonic` only) |
| `TRANSMOGRIFY_INPUT` | PipeWire node name of the microphone to use, overriding Preferences |
| `TRANSMOGRIFY_MODELS` | A different models folder |
| `TRANSMOGRIFY_PRESETS` | A different presets folder |
| `TRANSMOGRIFY_SOUNDS` | A different sounds folder |
| `TRANSMOGRIFY_ONNXRUNTIME` | Another ONNX Runtime library for RVC voices |

```sh
TRANSMOGRIFY_VOICE=supertonic TRANSMOGRIFY_SPEAKER=3 cargo run --release -p transmogrify
TRANSMOGRIFY_SAMPLE=~/my-character.wav cargo run --release -p transmogrify
```

## Keys that work in other apps

### Push to talk

Turn on **Preferences → Audio → Push to Talk** and choose a key for **Push to
Talk (Hold)** in Shortcuts: the microphone is then only on while the key is
held. Sounds, typed text and what the voice is still saying about words heard
before you let go carry on. Without the portal, tie the key's press to
`transmogrify --talk on` and its release to `transmogrify --talk off` (Sway:
`bindsym --release`, Hyprland: `bindr`); `--talk` alone toggles.

### Choosing keys

**Preferences → Shortcuts** lists everything a key can do: mute, switch between
your real and the transformed voice, pick a voice, play a sound or the music,
and speak a quick phrase. **Choose Keys…** opens your desktop's own dialog (it
needs the GlobalShortcuts portal, which KDE Plasma, GNOME 48 and Hyprland
have).

On any other desktop or window manager, tie keys to commands; each action has a
button that copies its command. They control the copy that is running:

```sh
transmogrify --mute                 # or --mute on, --mute off
transmogrify --toggle-voice
transmogrify --preset Gremlin       # or a number, see below
transmogrify --sound "Air Horn"     # --stop-sounds stops them all
transmogrify --music
transmogrify --talk on              # push to talk: on while held, off when let go
transmogrify --say "Be right back"
transmogrify --phrase 1
```

## OSC

Turn it on in Preferences › OSC. By default Transmogrify listens on UDP port
9010 and sends to 127.0.0.1:9011.

| Send to Transmogrify | Argument | Effect |
| --- | --- | --- |
| `/transmogrify/preset` | int (0 = None, 1 = Default Voice, 2 = first preset) or a name | Switch voice |
| `/transmogrify/mute` | bool, or nothing to toggle | Mute |
| `/transmogrify/source` | `"voice"` / `"real"`, bool, or nothing to toggle | Transformed or real voice |
| `/transmogrify/say` | string | Speak the text |
| `/transmogrify/phrase` | int (1 = first quick phrase) | Speak a quick phrase |
| `/transmogrify/sound` | int (1 = first sound, 0 = stop all) or a name | Play a sound |
| `/transmogrify/music` | bool, or nothing to toggle | Play or pause the music |
| `/transmogrify/talk` | bool, or nothing to toggle | Push to talk: microphone on or off |

| Transmogrify sends | Argument |
| --- | --- |
| `/transmogrify/transcript` | string, for each phrase recognized (not in Passthrough) or typed |
| `/transmogrify/speaking` | bool, when the virtual microphone starts or stops carrying sound |
| `/transmogrify/preset` | string, the active voice |
| `/transmogrify/source` | `"voice"` or `"real"` |
| `/transmogrify/muted` | bool |

The **VRChat** profile is optional. It sends to VRChat's port 9000, silences
the microphone while you are muted in game, shows the transcript in the
chatbox (can be turned off), and switches voices from an Int avatar parameter
named `TransmogrifyPreset` (same numbers as above).

VRChat finds Transmogrify through OSCQuery (announced with mDNS on your
network) and sends to a port of its own, so it works beside other VRChat OSC
tools such as VRCFaceTracking. If that cannot work (no network, or
**Work Beside Other OSC Tools** is off), Transmogrify listens on VRChat's port
9001 instead, which only one program can do.

## Measuring latency

`transmogrify-bench` runs WAV recordings of speech through recognition and
a voice, without PipeWire or the UI, and prints the delay per phrase:

```sh
cargo run --release -p transmogrify-bench -- recordings/*.wav
cargo run --release -p transmogrify-bench -- --voice supertonic --csv out.csv --save heard/ clip.wav
```

`--filters` picks the microphone filters to run first (`off`, `normal`,
`clean`, `noisy`, `people` or `broadcast`). `--save` writes each synthesized phrase as a WAV file so the voice can be
listened to. `--help` lists the options.

## Models and their licences

Models are downloaded, not bundled. Check each licence before
redistributing a model with the app.

| Model | Used for | Licence |
| --- | --- | --- |
| NVIDIA Parakeet TDT 0.6B v2 (English) | Speech recognition | CC-BY-4.0 |
| NVIDIA NeMo Conformer CTC small (English) | Telling how numbers were said | Check the NGC model card |
| Silero VAD | Detecting speech | MIT |
| DPDFNet 2 (48 kHz) | Noise suppression | Apache-2.0 |
| VoxLock | Voice Lock | Apache-2.0 |
| ZipVoice Distill | Voice cloning on the CPU | Apache-2.0 per its model card; trained on the Emilia dataset, so check before commercial use |
| Vocos 24 kHz | Vocoder for ZipVoice | MIT |
| Qwen3-TTS, through qwentts.cpp | Optional: cloning on the graphics card | Apache-2.0 (model), MIT (code) |
| ContentVec and RMVPE, as RVC provides them | Optional: RVC voices | MIT |
| ONNX Runtime (Microsoft’s build for graphics cards) | Optional: running RVC voices | MIT |
| Kyutai Pocket TTS | Alternative cloning, and the default voice’s sample | Weights CC-BY-4.0 |
| Supertonic 3 | Built-in voices | Weights OpenRAIL-M |
| SharpVox (code, CMU flite rules, CMUdict) and Whackintalk (code, CMUdict) | Classic voices, built in | MIT and BSD-style; see `THIRD_PARTY_NOTICES.md` |
| MAME's TMS5100/5110A/5220 tables | TI LPC classic voice, built in | BSD-3-Clause; see `THIRD_PARTY_NOTICES.md` |
| Wiktionary's American pronunciations of words the dictionary lacks | Cloned and UTAU voices, built in | CC BY-SA 4.0; see `THIRD_PARTY_NOTICES.md` |
| UTAU and DiffSinger voicebanks you add | UTAU voices | Each voicebank’s own terms |
| Online voices | Optional: speaking through a service | Each service’s own terms |

## Translations

Transmogrify is translated into German, Spanish, French and Brazilian
Portuguese. It follows the language of your desktop. These first translations
were machine-made, so corrections from native speakers are welcome.

Every user-visible string goes through `tr()` in
`crates/transmogrify/src/i18n.rs` (and the filters' names through `label()`
in the core library), in the files listed in `po/POTFILES.in`. The launcher
entry and the metainfo are translated too.

- `python3 po/extract.py` refreshes the template, `po/transmogrify.pot`,
  after strings change; CI fails while it is out of date. Then update a
  translation with `msgmerge --update po/de.po po/transmogrify.pot`.
- A new language: `msginit -i po/transmogrify.pot -o po/xx.po -l xx`, and add
  `xx` to `po/LINGUAS`.
- `po/build.sh` compiles them into `target/translations`; `install.sh` and
  the packages use it, and need gettext (`msgfmt`) to build.
- To try one without installing:
  `po/build.sh && TRANSMOGRIFY_LOCALEDIR=target/translations/locale LANGUAGE=fr target/release/transmogrify`.
