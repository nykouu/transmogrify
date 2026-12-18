//! The soundboard: short sounds and a background track that are mixed into
//! the virtual microphone.
//!
//! [`Soundboard`] is what the user set up and is saved to disk, with copies of
//! the audio files next to it. [`Player`] runs on the audio side: it decodes
//! on its own thread and keeps a short queue filled for the realtime code.

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{anyhow, bail, Context as _, Result};
use serde::{Deserialize, Serialize};
use sherpa_onnx::LinearResampler;
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{Decoder, DecoderOptions, CODEC_TYPE_NULL};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::{FormatOptions, FormatReader};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

use crate::SAMPLE_RATE;

/// File names offered when adding sounds.
pub const EXTENSIONS: [&str; 9] = [
    "wav", "mp3", "ogg", "oga", "flac", "m4a", "mp4", "aac", "mka",
];

const CONFIG_FILE: &str = "sounds.toml";

// ── What the user set up ────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Sound {
    pub id: u32,
    pub name: String,
    /// File name in the soundboard's folder.
    file: String,
    /// 0.0 to 1.0.
    pub volume: f32,
}

/// Background music of a voice. The file lies in the voice's folder.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Music {
    pub name: String,
    file: String,
    /// 0.0 to 1.0.
    #[serde(default = "music_volume")]
    pub volume: f32,
    #[serde(default = "yes", rename = "loop")]
    pub looping: bool,
}

fn music_volume() -> f32 {
    0.4
}

fn yes() -> bool {
    true
}

impl Music {
    pub fn new(imported: Imported) -> Self {
        Self {
            name: imported.name,
            file: imported.file,
            volume: music_volume(),
            looping: true,
        }
    }

    /// Where the file is, given the voice's folder.
    pub fn path(&self, dir: &Path) -> PathBuf {
        dir.join(&self.file)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Soundboard {
    /// Volume of all sounds, 0.0 to 1.0.
    pub volume: f32,
    /// Play sounds on the user's own speakers even without monitoring.
    pub hear: bool,
    /// The music played while no voice is used.
    #[serde(rename = "plain-music", skip_serializing_if = "Option::is_none")]
    pub plain_music: Option<Music>,
    /// The music of the Default Voice; presets have their own.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub music: Option<Music>,
    #[serde(rename = "sound")]
    pub sounds: Vec<Sound>,
    #[serde(skip)]
    dir: PathBuf,
}

impl Default for Soundboard {
    fn default() -> Self {
        Self {
            volume: 0.7,
            hear: true,
            plain_music: None,
            music: None,
            sounds: Vec::new(),
            dir: PathBuf::new(),
        }
    }
}

impl Soundboard {
    /// Loads the soundboard from the user's data folder.
    pub fn load_default() -> Self {
        let dir = crate::models::models_dir().with_file_name("sounds");
        let dir = std::env::var_os("TRANSMOGRIFY_SOUNDS")
            .filter(|v| !v.is_empty())
            .map_or(dir, PathBuf::from);
        Self::load(dir)
    }

    pub fn load(dir: PathBuf) -> Self {
        let path = dir.join(CONFIG_FILE);
        let mut board = match std::fs::read_to_string(&path) {
            Ok(text) => toml::from_str(&text).unwrap_or_else(|err| {
                log::warn!("ignoring {}: {err}", path.display());
                Self::default()
            }),
            Err(_) => Self::default(),
        };
        board.dir = dir;
        board
    }

    pub fn save(&self) {
        let result = toml::to_string_pretty(self)
            .context("cannot encode the soundboard")
            .and_then(|text| {
                std::fs::create_dir_all(&self.dir)?;
                std::fs::write(self.dir.join(CONFIG_FILE), text)?;
                Ok(())
            });
        if let Err(err) = result {
            log::error!("could not save the soundboard: {err:#}");
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn sound_path(&self, id: u32) -> Option<PathBuf> {
        let sound = self.sounds.iter().find(|s| s.id == id)?;
        Some(self.dir.join(&sound.file))
    }

    /// Adds a sound made with [`import`].
    pub fn add(&mut self, imported: Imported) -> u32 {
        let id = self.sounds.iter().map(|s| s.id).max().unwrap_or(0) + 1;
        self.sounds.push(Sound {
            id,
            name: imported.name,
            file: imported.file,
            volume: 1.0,
        });
        id
    }

    pub fn sound_mut(&mut self, id: u32) -> Option<&mut Sound> {
        self.sounds.iter_mut().find(|s| s.id == id)
    }

    pub fn remove(&mut self, id: u32) {
        if let Some(path) = self.sound_path(id) {
            let _ = std::fs::remove_file(path);
        }
        self.sounds.retain(|s| s.id != id);
    }
}

/// An audio file copied into the soundboard's folder.
#[derive(Debug)]
pub struct Imported {
    pub name: String,
    file: String,
}

/// Checks that `source` can be played and copies it into `dir`. May take a
/// moment for long files.
pub fn import(dir: &Path, source: &Path) -> Result<Imported> {
    if Track::open(source)?.read(1)?.is_empty() {
        bail!("there is no sound in this file");
    }
    let name = source
        .file_stem()
        .map(|stem| stem.to_string_lossy().trim().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "Sound".into());
    let slug: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .take(40)
        .collect();
    let extension = source
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    let mut n = 1;
    let file = loop {
        let file = if n == 1 {
            format!("{slug}.{extension}")
        } else {
            format!("{slug}-{n}.{extension}")
        };
        // Creating it here keeps two imports at once apart.
        match std::fs::File::create_new(dir.join(&file)) {
            Ok(_) => break file,
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => n += 1,
            Err(err) => return Err(err).context("cannot copy the file"),
        }
    };
    if let Err(err) = std::fs::copy(source, dir.join(&file)) {
        let _ = std::fs::remove_file(dir.join(&file));
        return Err(err).context("cannot copy the file");
    }
    Ok(Imported { name, file })
}

// ── Decoding ────────────────────────────────────────────────────────────────

/// An audio file, read as mono at [`SAMPLE_RATE`].
struct Track {
    path: PathBuf,
    format: Box<dyn FormatReader>,
    decoder: Box<dyn Decoder>,
    track_id: u32,
    resampler: Option<(u32, LinearResampler)>,
    /// Decoded and not read yet.
    ready: Vec<f32>,
}

impl Track {
    fn open(path: &Path) -> Result<Self> {
        let file =
            std::fs::File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
        let mut hint = Hint::new();
        if let Some(extension) = path.extension().and_then(|e| e.to_str()) {
            hint.with_extension(extension);
        }
        let format = symphonia::default::get_probe()
            .format(
                &hint,
                MediaSourceStream::new(Box::new(file), Default::default()),
                &FormatOptions {
                    enable_gapless: true,
                    ..Default::default()
                },
                &MetadataOptions::default(),
            )
            .context("this is not an audio file that can be played")?
            .format;
        let track = format
            .tracks()
            .iter()
            .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
            .ok_or_else(|| anyhow!("there is no sound in this file"))?;
        let decoder = symphonia::default::get_codecs()
            .make(&track.codec_params, &DecoderOptions::default())
            .context("this kind of audio cannot be played")?;
        Ok(Self {
            path: path.to_path_buf(),
            track_id: track.id,
            format,
            decoder,
            resampler: None,
            ready: Vec::new(),
        })
    }

    /// Goes back to the start, keeping what is not read yet.
    fn rewind(&mut self) -> Result<()> {
        let mut again = Self::open(&self.path)?;
        again.ready = std::mem::take(&mut self.ready);
        again.resampler = self.resampler.take();
        *self = again;
        Ok(())
    }

    /// Up to `count` samples; fewer only at the end.
    fn read(&mut self, count: usize) -> Result<Vec<f32>> {
        while self.ready.len() < count {
            let packet = match self.format.next_packet() {
                Ok(packet) => packet,
                Err(SymphoniaError::IoError(err))
                    if err.kind() == std::io::ErrorKind::UnexpectedEof =>
                {
                    break
                }
                // The format changes midway (chained Ogg files).
                Err(SymphoniaError::ResetRequired) => break,
                Err(err) => return Err(err).context("the file is damaged"),
            };
            if packet.track_id() != self.track_id {
                continue;
            }
            let decoded = match self.decoder.decode(&packet) {
                Ok(decoded) => decoded,
                // A bad piece in the middle; the rest is usually fine.
                Err(SymphoniaError::DecodeError(err)) => {
                    log::debug!("{}: {err}", self.path.display());
                    continue;
                }
                Err(err) => return Err(err).context("the file is damaged"),
            };
            let spec = *decoded.spec();
            let channels = spec.channels.count().max(1);
            let mut samples = SampleBuffer::<f32>::new(decoded.capacity() as u64, spec);
            samples.copy_interleaved_ref(decoded);
            let mono: Vec<f32> = samples
                .samples()
                .chunks(channels)
                .map(|frame| {
                    let sum: f32 = frame.iter().filter(|v| v.is_finite()).sum();
                    sum / channels as f32
                })
                .collect();
            // The resampler returns garbage for empty chunks.
            if mono.is_empty() {
                continue;
            }
            if spec.rate == SAMPLE_RATE {
                self.ready.extend(mono);
                continue;
            }
            if self.resampler.as_ref().is_none_or(|(r, _)| *r != spec.rate) {
                let resampler = LinearResampler::create(spec.rate as i32, SAMPLE_RATE as i32)
                    .ok_or_else(|| anyhow!("cannot convert {} Hz", spec.rate))?;
                self.resampler = Some((spec.rate, resampler));
            }
            if let Some((_, resampler)) = &self.resampler {
                self.ready.extend(resampler.resample(&mono, false));
            }
        }
        let count = count.min(self.ready.len());
        Ok(self.ready.drain(..count).collect())
    }
}

// ── Playing ─────────────────────────────────────────────────────────────────

/// Volumes are 0.0 to 1.0 as on a slider.
#[derive(Debug, Clone, PartialEq)]
pub enum SoundCommand {
    /// Starts a sound, over any copies of it that are still playing.
    Play {
        id: u32,
        path: PathBuf,
        volume: f32,
    },
    Stop(u32),
    StopSounds,
    /// Starts background music, or goes on if this file was paused.
    PlayMusic {
        path: PathBuf,
        volume: f32,
        looping: bool,
    },
    PauseMusic,
    /// Forgets the music, so that it starts over next time.
    StopMusic,
    SoundVolume(u32, f32),
    Volume(f32),
    MusicVolume(f32),
    LoopMusic(bool),
}

#[derive(Debug, Clone, PartialEq)]
pub enum SoundEvent {
    /// The sound is over, every copy of it, by itself or because it was
    /// stopped.
    Stopped(u32),
    /// The music reached its end.
    MusicEnded,
    /// The sound (or `None`, the music) could not be played.
    Failed(Option<u32>, String),
}

/// One sample of the sounds and one of the music. They stay apart until the
/// end because the user may hear only one of them.
pub(crate) type Pair = (f32, f32);

/// Samples mixed at once (10 ms).
const BLOCK: usize = SAMPLE_RATE as usize / 100;
/// Samples kept ready: longer than the usual PipeWire periods, short enough
/// for sounds to start right away (85 ms).
const AHEAD: usize = 4096;
pub(crate) const QUEUE: usize = AHEAD * 2;
/// Copies of one sound that play at once; pressing faster lets the oldest
/// go, so that it stays clear what is pressed.
const COPIES: usize = 6;

/// A volume slider's position as a factor; halfway sounds about half as loud.
fn gain(volume: f32) -> f32 {
    let volume = volume.clamp(0.0, 1.0);
    volume * volume
}

#[derive(Clone, Copy, PartialEq)]
enum Wanted {
    Playing,
    Paused,
    Stopped,
}

struct Playing {
    track: Track,
    volume: f32,
    /// Moves towards the volume, so that changes do not click.
    gain: f32,
    wanted: Wanted,
}

impl Playing {
    /// Adds the next block to `mix`. Returns false when it is over.
    fn mix(&mut self, mix: &mut [f32], master: f32, looping: bool) -> Result<bool> {
        let target = match self.wanted {
            Wanted::Playing => gain(self.volume) * gain(master),
            Wanted::Paused | Wanted::Stopped => 0.0,
        };
        if target == 0.0 && self.gain == 0.0 {
            match self.wanted {
                Wanted::Paused => return Ok(true),
                Wanted::Stopped => return Ok(false),
                // Goes on silently.
                Wanted::Playing => {}
            }
        }
        let mut block = self.track.read(mix.len())?;
        while block.len() < mix.len() && looping {
            self.track.rewind()?;
            let more = self.track.read(mix.len() - block.len())?;
            if more.is_empty() {
                bail!("there is no sound in this file");
            }
            block.extend(more);
        }
        let step = (target - self.gain) / mix.len() as f32;
        for (out, sample) in mix.iter_mut().zip(&block) {
            self.gain += step;
            *out += sample * self.gain;
        }
        self.gain = target;
        Ok(block.len() == mix.len() && self.wanted != Wanted::Stopped)
    }
}

/// Mixes sounds and music. Separate from the thread so it can be tested.
struct Mixer {
    sounds: Vec<(u32, Playing)>,
    music: Option<Playing>,
    /// Music that was replaced and is fading out.
    fading: Vec<Playing>,
    volume: f32,
    loop_music: bool,
    events: mpsc::Sender<SoundEvent>,
}

impl Mixer {
    fn new(events: mpsc::Sender<SoundEvent>) -> Self {
        Self {
            sounds: Vec::new(),
            music: None,
            fading: Vec::new(),
            volume: Soundboard::default().volume,
            loop_music: true,
            events,
        }
    }

    fn failed(&self, id: Option<u32>, err: &anyhow::Error) {
        log::warn!("cannot play: {err:#}");
        let _ = self.events.send(SoundEvent::Failed(id, format!("{err:#}")));
    }

    fn command(&mut self, command: SoundCommand) {
        match command {
            SoundCommand::Play { id, path, volume } => {
                let mut copies = self
                    .sounds
                    .iter_mut()
                    .filter(|(known, sound)| *known == id && sound.wanted != Wanted::Stopped)
                    .collect::<Vec<_>>();
                if copies.len() >= COPIES {
                    copies[0].1.wanted = Wanted::Stopped;
                }
                match Track::open(&path) {
                    Ok(track) => self.sounds.push((
                        id,
                        Playing {
                            track,
                            volume,
                            // Sounds often start with a bang; do not soften it.
                            gain: gain(volume) * gain(self.volume),
                            wanted: Wanted::Playing,
                        },
                    )),
                    Err(err) => self.failed(Some(id), &err),
                }
            }
            SoundCommand::Stop(id) => {
                for (known, sound) in &mut self.sounds {
                    if *known == id {
                        sound.wanted = Wanted::Stopped;
                    }
                }
            }
            SoundCommand::StopSounds => {
                for (_, sound) in &mut self.sounds {
                    sound.wanted = Wanted::Stopped;
                }
            }
            SoundCommand::PlayMusic {
                path,
                volume,
                looping,
            } => {
                self.loop_music = looping;
                if let Some(music) = self.music.as_mut().filter(|m| m.track.path == path) {
                    music.wanted = Wanted::Playing;
                    music.volume = volume;
                    return;
                }
                self.fade_out();
                match Track::open(&path) {
                    Ok(track) => {
                        self.music = Some(Playing {
                            track,
                            volume,
                            gain: 0.0,
                            wanted: Wanted::Playing,
                        })
                    }
                    Err(err) => self.failed(None, &err),
                }
            }
            SoundCommand::PauseMusic => {
                if let Some(music) = &mut self.music {
                    music.wanted = Wanted::Paused;
                }
            }
            SoundCommand::StopMusic => self.fade_out(),
            SoundCommand::SoundVolume(id, volume) => {
                for (known, sound) in &mut self.sounds {
                    if *known == id {
                        sound.volume = volume;
                    }
                }
            }
            SoundCommand::Volume(volume) => self.volume = volume,
            SoundCommand::MusicVolume(volume) => {
                if let Some(music) = &mut self.music {
                    music.volume = volume;
                }
            }
            SoundCommand::LoopMusic(on) => self.loop_music = on,
        }
    }

    /// Lets go of the current music without a click.
    fn fade_out(&mut self) {
        if let Some(mut music) = self.music.take() {
            music.wanted = Wanted::Stopped;
            self.fading.push(music);
        }
    }

    /// Whether there is anything to mix.
    fn active(&self) -> bool {
        !self.sounds.is_empty()
            || !self.fading.is_empty()
            || self
                .music
                .as_ref()
                .is_some_and(|m| m.wanted != Wanted::Paused || m.gain != 0.0)
    }

    fn block(&mut self, mix: &mut [f32], music_mix: &mut [f32]) {
        mix.fill(0.0);
        music_mix.fill(0.0);
        self.fading
            .retain_mut(|music| matches!(music.mix(music_mix, 1.0, false), Ok(true)));
        let (volume, mut ended, mut failed) = (self.volume, Vec::new(), Vec::new());
        self.sounds
            .retain_mut(|(id, sound)| match sound.mix(mix, volume, false) {
                Ok(true) => true,
                Ok(false) => {
                    ended.push(*id);
                    false
                }
                Err(err) => {
                    failed.push((*id, err));
                    false
                }
            });
        for (id, err) in failed {
            // The other copies would fail as well.
            self.sounds.retain(|(known, _)| *known != id);
            self.failed(Some(id), &err);
        }
        ended.dedup();
        for id in ended {
            if !self.sounds.iter().any(|(known, _)| *known == id) {
                let _ = self.events.send(SoundEvent::Stopped(id));
            }
        }
        if let Some(music) = &mut self.music {
            match music.mix(music_mix, 1.0, self.loop_music) {
                Ok(true) => {}
                Ok(false) => {
                    let _ = self.events.send(SoundEvent::MusicEnded);
                    self.music = None;
                }
                Err(err) => {
                    self.music = None;
                    self.failed(None, &err);
                }
            }
        }
    }
}

/// The thread that decodes and mixes. It ends when this is dropped.
pub(crate) struct Player {
    commands: Option<mpsc::Sender<SoundCommand>>,
    events: std::sync::Mutex<mpsc::Receiver<SoundEvent>>,
    thread: Option<JoinHandle<()>>,
}

impl Player {
    pub(crate) fn start(queue: rtrb::Producer<Pair>) -> Result<Self> {
        let (commands, receiver) = mpsc::channel();
        let (sender, events) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("transmogrify-sounds".into())
            .spawn(move || play(Mixer::new(sender), &receiver, queue))
            .context("could not start the sound thread")?;
        Ok(Self {
            commands: Some(commands),
            events: std::sync::Mutex::new(events),
            thread: Some(thread),
        })
    }

    pub(crate) fn command(&self, command: SoundCommand) {
        if let Some(commands) = &self.commands {
            let _ = commands.send(command);
        }
    }

    pub(crate) fn poll_event(&self) -> Option<SoundEvent> {
        self.events.lock().ok()?.try_recv().ok()
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.commands = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn play(
    mut mixer: Mixer,
    commands: &mpsc::Receiver<SoundCommand>,
    mut queue: rtrb::Producer<Pair>,
) {
    let (mut mix, mut music) = ([0.0; BLOCK], [0.0; BLOCK]);
    loop {
        // Sleep until there is something to do: a command, or room in the
        // queue again.
        let command = if mixer.active() {
            match commands.recv_timeout(Duration::from_millis(5)) {
                Ok(command) => Some(command),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
        } else {
            match commands.recv() {
                Ok(command) => Some(command),
                Err(_) => return,
            }
        };
        if let Some(command) = command {
            mixer.command(command);
            while let Ok(command) = commands.try_recv() {
                mixer.command(command);
            }
        }
        while mixer.active() && queue.buffer().capacity() - queue.slots() < AHEAD {
            mixer.block(&mut mix, &mut music);
            for pair in mix.into_iter().zip(music) {
                let _ = queue.push(pair);
            }
        }
    }
}

/// Mixes sounds onto the voice without letting the sum distort harshly.
pub(crate) fn add(voice: f32, sounds: f32) -> f32 {
    const KNEE: f32 = 0.8;
    if sounds == 0.0 {
        return voice;
    }
    let sum = voice + sounds;
    if sum.abs() <= KNEE {
        return sum;
    }
    let over = (sum.abs() - KNEE) / (1.0 - KNEE);
    (KNEE + (1.0 - KNEE) * over.tanh()).copysign(sum)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("transmogrify-sounds-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn tone(path: &Path, rate: u32, seconds: f32) {
        let samples: Vec<f32> = (0..(rate as f32 * seconds) as usize)
            .map(|i| 0.5 * (i as f32 * 440.0 * std::f32::consts::TAU / rate as f32).sin())
            .collect();
        crate::wav::write(path, &samples, rate).unwrap();
    }

    fn rms(samples: &[f32]) -> f32 {
        (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt()
    }

    #[test]
    fn files_are_read_at_the_right_length() {
        let dir = folder("read");
        for rate in [48_000, 44_100, 16_000] {
            let path = dir.join(format!("{rate}.wav"));
            tone(&path, rate, 1.0);
            let samples = Track::open(&path).unwrap().read(usize::MAX).unwrap();
            assert!(samples.len().abs_diff(48_000) < 200, "{}", samples.len());
            assert!((rms(&samples) - 0.353).abs() < 0.01);
        }
        std::fs::write(dir.join("text.mp3"), "not audio").unwrap();
        assert!(import(&dir, &dir.join("text.mp3")).is_err());
    }

    #[test]
    fn sounds_can_be_pressed_again_and_again() {
        let dir = folder("pressed");
        let path = dir.join("beep.wav");
        tone(&path, SAMPLE_RATE, 0.5);
        let (sender, events) = mpsc::channel();
        let mut mixer = Mixer::new(sender);
        let (mut mix, mut music) = (vec![0.0; BLOCK], vec![0.0; BLOCK]);
        let play = SoundCommand::Play {
            id: 7,
            path: path.clone(),
            volume: 1.0,
        };
        mixer.command(play.clone());
        mixer.block(&mut mix, &mut music);
        let one = rms(&mix);
        // A second press adds a copy instead of starting over.
        mixer.command(play.clone());
        mixer.block(&mut mix, &mut music);
        assert_eq!(mixer.sounds.len(), 2);
        assert!(rms(&mix) > 0.0 && one > 0.0);
        for _ in 0..10 {
            mixer.command(play.clone());
        }
        for _ in 0..3 {
            mixer.block(&mut mix, &mut music);
        }
        assert_eq!(mixer.sounds.len(), COPIES);
        // Only when the last copy ends is the sound over.
        for _ in 0..60 {
            mixer.block(&mut mix, &mut music);
        }
        assert_eq!(
            events.try_iter().collect::<Vec<_>>(),
            [SoundEvent::Stopped(7)]
        );
        assert!(mixer.sounds.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_soundboard_survives_being_saved() {
        let dir = folder("save");
        tone(&dir.join("Air Horn!.wav"), 48_000, 0.1);
        let home = dir.join("board");
        let mut board = Soundboard::load(home.clone());
        let first = board.add(import(&home, &dir.join("Air Horn!.wav")).unwrap());
        let second = board.add(import(&home, &dir.join("Air Horn!.wav")).unwrap());
        board.music = Some(Music::new(
            import(&home, &dir.join("Air Horn!.wav")).unwrap(),
        ));
        board.sound_mut(second).unwrap().volume = 0.5;
        board.save();
        let mut again = Soundboard::load(home);
        assert_eq!(again, board);
        assert_eq!(again.sounds[0].name, "Air Horn!");
        // Same name, but a copy of its own.
        let paths = [
            again.sound_path(first).unwrap(),
            again.sound_path(second).unwrap(),
            again.music.as_ref().unwrap().path(again.dir()),
        ];
        assert!(paths.iter().all(|p| p.is_file()));
        assert!(paths[0] != paths[1] && paths[1] != paths[2]);
        again.remove(first);
        assert!(!paths[0].exists() && paths[1].exists() && paths[2].exists());
    }

    #[test]
    fn sounds_end_and_music_loops() {
        let dir = folder("mix");
        let path = dir.join("a.wav");
        tone(&path, 48_000, 0.1);
        let (sender, events) = mpsc::channel();
        let mut mixer = Mixer::new(sender);
        mixer.command(SoundCommand::Volume(1.0));
        let music = |path: &Path| SoundCommand::PlayMusic {
            path: path.to_path_buf(),
            volume: 1.0,
            looping: true,
        };
        let run = |mixer: &mut Mixer, blocks: usize| -> Vec<f32> {
            let (mut mix, mut music) = ([0.0; BLOCK], [0.0; BLOCK]);
            (0..blocks)
                .flat_map(|_| {
                    mixer.block(&mut mix, &mut music);
                    // Only one of them plays at a time here.
                    assert!(rms(&mix) == 0.0 || rms(&music) == 0.0);
                    std::array::from_fn::<f32, BLOCK, _>(|i| mix[i] + music[i])
                })
                .collect()
        };

        mixer.command(SoundCommand::Play {
            id: 7,
            path: path.clone(),
            volume: 1.0,
        });
        let heard = run(&mut mixer, 20);
        assert!((rms(&heard[..4800]) - 0.353).abs() < 0.01);
        assert_eq!(rms(&heard[4800..]), 0.0);
        assert_eq!(events.try_recv(), Ok(SoundEvent::Stopped(7)));
        assert!(!mixer.active());

        mixer.command(music(&path));
        let heard = run(&mut mixer, 100);
        assert!((rms(&heard[480..]) - 0.353).abs() < 0.01);
        mixer.command(SoundCommand::PauseMusic);
        run(&mut mixer, 1);
        assert!(!mixer.active());
        mixer.command(music(&path));
        assert!(rms(&run(&mut mixer, 2)) > 0.1);
        mixer.command(SoundCommand::LoopMusic(false));
        run(&mut mixer, 20);
        assert!(!mixer.active());
        assert_eq!(events.try_recv(), Ok(SoundEvent::MusicEnded));

        // Changing to another file stops the first one.
        let other = dir.join("b.wav");
        tone(&other, 48_000, 0.1);
        mixer.command(music(&path));
        run(&mut mixer, 5);
        mixer.command(music(&other));
        run(&mut mixer, 2);
        assert!(mixer.fading.is_empty());
        assert_eq!(mixer.music.as_ref().unwrap().track.path, other);
        mixer.command(SoundCommand::StopMusic);
        run(&mut mixer, 1);
        assert!(!mixer.active());
        assert!(events.try_recv().is_err());

        mixer.command(music(&dir.join("gone.wav")));
        assert!(matches!(events.try_recv(), Ok(SoundEvent::Failed(None, _))));
    }

    #[test]
    fn mixing_never_exceeds_full_scale() {
        assert_eq!(add(0.5, 0.0), 0.5);
        assert_eq!(add(0.25, 0.25), 0.5);
        assert!(add(1.0, 1.0) <= 1.0 && add(1.0, 1.0) > 0.95);
        assert!(add(-1.0, -1.0) >= -1.0);
    }
}
