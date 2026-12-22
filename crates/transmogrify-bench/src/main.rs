//! Latency benchmark for the Transmogrify pipeline.
//!
//! Runs recorded clips through speech recognition and the voice backend
//! (file in, no PipeWire or UI) and reports how long each stage takes:
//!
//! ```sh
//! transmogrify-bench clip1.wav clip2.wav
//! transmogrify-bench --voice supertonic --csv results.csv recordings/*.wav
//! ```
//!
//! For every phrase the pipeline would speak it prints:
//!
//! - **wait**: how long after the last word the phrase was recognized
//!   (the pause that ends it, plus recognition if that takes longer),
//! - **synth**: time spent in the voice backend,
//! - **latency**: wait + synth, the delay a listener would notice,
//! - **rtf**: synthesis time divided by the length of the audio produced
//!   (below 1.0 means faster than real time).

use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{anyhow, bail, Context as _, Result};
use transmogrify_core::chain::{Chain, ChainCommand, ChainConfig, Levels, Recipe};
use transmogrify_core::filters::FilterKind;
use transmogrify_core::models::{models_dir, stt_installed, voice_installed};
use transmogrify_core::reference;
use transmogrify_core::stt::{PhraseListener, SpeechToText, Transcriber, DEFAULT_PAUSE_SECS};
use transmogrify_core::tts::{default_reference, ReferenceClip, VoiceModel, VoiceParams};
use transmogrify_core::SAMPLE_RATE;

struct Options {
    clips: Vec<PathBuf>,
    models: PathBuf,
    csv: Option<PathBuf>,
    save: Option<PathBuf>,
    voice: VoiceParams,
    voice_model: VoiceModel,
    threads: i32,
    filters: ChainConfig,
    pause: f32,
    silent: bool,
    words: Vec<String>,
}

const USAGE: &str = "\
Usage: transmogrify-bench [options] <clip.wav>...

Options:
  --models <dir>   Folder holding the models (default: the app's data folder)
  --csv <file>     Also write one row per phrase to a CSV file
  --save <dir>     Save each synthesized phrase as a WAV file to listen to
  --voice <name>   Voice model: zipvoice (default), pocket or supertonic
  --sample <wav>   Voice sample to clone (zipvoice, pocket)
  --speaker <n>    Built-in speaker number (supertonic only, default 0)
  --speed <x>      Speaking rate (default 1.0)
  --steps <n>      Refinement steps; fewer is faster and rougher
  --threads <n>    Threads per model (default 2)
  --filters <name> Microphone filters: off, normal, clean (default), noisy,
                   people or broadcast
  --keep-voice <wav>  Whose voice Voice Lock keeps (after --filters people)
  --pause <s>      Silence that ends a phrase (default 0.6)
  --words <list>   Words to listen for, separated by commas
  --light          Faster, rougher voice
  --no-voice       Only recognize, do not speak
";

fn parse_args() -> Result<Options> {
    let mut options = Options {
        clips: Vec::new(),
        models: models_dir(),
        csv: None,
        save: None,
        voice: VoiceParams::default(),
        voice_model: VoiceModel::Zip,
        threads: 2,
        filters: ChainConfig::default(),
        pause: DEFAULT_PAUSE_SECS,
        silent: false,
        words: Vec::new(),
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = |name: &str| args.next().ok_or_else(|| anyhow!("{name} needs a value"));
        match arg.as_str() {
            "-h" | "--help" => {
                print!("{USAGE}");
                std::process::exit(0);
            }
            "--models" => options.models = value("--models")?.into(),
            "--csv" => options.csv = Some(value("--csv")?.into()),
            "--save" => options.save = Some(value("--save")?.into()),
            "--voice" => {
                let name = value("--voice")?;
                options.voice_model = VoiceModel::from_id(&name)
                    .ok_or_else(|| anyhow!("unknown voice model {name}"))?;
            }
            "--sample" => {
                let path = PathBuf::from(value("--sample")?);
                options.voice.reference = Some(Arc::new(ReferenceClip::read(&path)?));
            }
            "--speaker" => {
                options.voice.speaker = value("--speaker")?.parse().context("--speaker")?
            }
            "--steps" => options.voice.steps = Some(value("--steps")?.parse().context("--steps")?),
            "--speed" => options.voice.speed = value("--speed")?.parse().context("--speed")?,
            "--threads" => options.threads = value("--threads")?.parse().context("--threads")?,
            "--filters" => {
                options.filters = match value("--filters")?.as_str() {
                    "off" => ChainConfig {
                        enabled: false,
                        ..ChainConfig::default()
                    },
                    "normal" => {
                        let mut config = Recipe::Clean.build();
                        let kind = FilterKind::NoiseSuppression;
                        kind.set(&mut config.stages[0].params, "level", 0.0);
                        config
                    }
                    "clean" => Recipe::Clean.build(),
                    "noisy" => Recipe::Noisy.build(),
                    "people" => Recipe::Company.build(),
                    "broadcast" => Recipe::Broadcast.build(),
                    other => bail!("unknown filters {other}"),
                }
            }
            "--keep-voice" => {
                let path = PathBuf::from(value("--keep-voice")?);
                for stage in &mut options.filters.stages {
                    stage.sample = Some(path.clone());
                }
            }
            "--pause" => options.pause = value("--pause")?.parse().context("--pause")?,
            "--light" => options.voice.light = true,
            "--words" => {
                options.words = value("--words")?
                    .split(',')
                    .map(|word| word.trim().to_string())
                    .collect()
            }
            "--no-voice" => options.silent = true,
            other if other.starts_with('-') => bail!("unknown option {other}\n\n{USAGE}"),
            clip => options.clips.push(clip.into()),
        }
    }
    if options.clips.is_empty() {
        bail!("no clips given\n\n{USAGE}");
    }
    Ok(options)
}

struct PhraseRow {
    clip: String,
    text: String,
    wait_ms: f64,
    synth_ms: f64,
    speech_ms: f64,
}

impl PhraseRow {
    fn latency_ms(&self) -> f64 {
        self.wait_ms + self.synth_ms
    }
    fn rtf(&self) -> f64 {
        if self.speech_ms > 0.0 {
            self.synth_ms / self.speech_ms
        } else {
            0.0
        }
    }
}

fn main() -> Result<()> {
    transmogrify_core::memory::configure();
    transmogrify_core::qwen_host::run_if_requested();
    let mut options = parse_args()?;
    if !stt_installed(&options.models) || !voice_installed(&options.models, options.voice_model) {
        bail!(
            "models missing in {} (run scripts/fetch-models.sh)",
            options.models.display()
        );
    }

    let started = Instant::now();
    let transcriber = Arc::new(Transcriber::load(&options.models, options.threads)?);
    transcriber.listen_for(&options.words)?;
    let mut voice =
        options
            .voice_model
            .load(&options.models, options.threads, options.voice.light)?;
    println!(
        "models loaded in {:.1} s ({} voice with {} built-in speakers, {} threads each)",
        started.elapsed().as_secs_f64(),
        options.voice_model.id(),
        voice.capabilities().speakers,
        options.threads
    );
    if options.voice_model.needs_transcript() && !options.silent {
        let clip = match options.voice.reference.take() {
            Some(clip) => clip,
            None => Arc::new(default_reference(&options.models)?),
        };
        let ready = reference::prepare(&clip, &options.models, &transcriber)?;
        println!(
            "voice sample: {:.1} s used, “{}”",
            ready.samples.len() as f32 / ready.sample_rate as f32,
            ready.text.as_deref().unwrap_or_default()
        );
        options.voice.reference = Some(Arc::new(ready));
    }
    println!();

    let mut rows = Vec::new();
    for clip in &options.clips {
        let name = clip
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let wave = transmogrify_core::wav::read(clip)?;
        let clip_secs = f64::from(wave.seconds());
        // The microphone path runs at the pipeline's rate.
        let mut samples = resample(&wave.samples, wave.sample_rate)?;
        // Silence at the end lets the recognizer hear the final pause.
        samples.extend(std::iter::repeat_n(
            0.0,
            ((options.pause + 0.6) * SAMPLE_RATE as f32) as usize,
        ));

        let (events, _events) = std::sync::mpsc::channel();
        let mut chain = Chain::new(&options.models, events, Levels::default());
        chain.command(ChainCommand::Configure(options.filters.clone()));
        while !chain.settled() {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let mut stt = PhraseListener::load(&options.models, transcriber.clone())?;
        stt.set_pause(options.pause);
        let (mut clean_secs, mut listen_secs) = (0.0, 0.0);
        let first_row = rows.len();
        // 20 ms chunks, as the live pipeline feeds them.
        let mut phrases = Vec::new();
        for chunk in samples.chunks(SAMPLE_RATE as usize / 50) {
            let t = Instant::now();
            let cleaned = chain.process(chunk);
            clean_secs += t.elapsed().as_secs_f64();
            let t = Instant::now();
            let heard = stt.accept(SAMPLE_RATE, &cleaned);
            let took = t.elapsed().as_secs_f64();
            listen_secs += took;
            phrases.extend(
                heard
                    .into_iter()
                    .filter(|h| h.is_final && !h.text.is_empty())
                    .map(|h| (h, took)),
            );
        }
        for (hypothesis, took) in phrases {
            let text = hypothesis.text;
            let t = Instant::now();
            let audio = if options.silent {
                Vec::new()
            } else {
                voice.synthesize(&text, &options.voice)?
            };
            let synth_ms = t.elapsed().as_secs_f64() * 1000.0;
            if let (Some(dir), false) = (&options.save, options.silent) {
                std::fs::create_dir_all(dir)
                    .with_context(|| format!("cannot create {}", dir.display()))?;
                let stem = clip.file_stem().unwrap_or_default().to_string_lossy();
                let path = dir.join(format!("{stem}-{:02}.wav", rows.len() - first_row + 1));
                transmogrify_core::wav::write(&path, &audio, voice.sample_rate())?;
            }
            rows.push(PhraseRow {
                clip: name.clone(),
                text,
                wait_ms: (f64::from(hypothesis.seconds_since_last_word) + took) * 1000.0,
                synth_ms,
                speech_ms: audio.len() as f64 / f64::from(voice.sample_rate()) * 1000.0,
            });
        }

        println!(
            "{name}: {clip_secs:.1} s of audio, cleaning rtf {:.2}, recognition rtf {:.2}",
            clean_secs / clip_secs.max(0.001),
            listen_secs / clip_secs.max(0.001)
        );
        for row in &rows[first_row..] {
            println!(
                "  wait {:>4.0} ms  synth {:>4.0} ms  latency {:>4.0} ms  rtf {:.2}  “{}”",
                row.wait_ms,
                row.synth_ms,
                row.latency_ms(),
                row.rtf(),
                row.text
            );
        }
    }

    if !rows.is_empty() {
        let mut latencies: Vec<f64> = rows.iter().map(PhraseRow::latency_ms).collect();
        latencies.sort_by(f64::total_cmp);
        let mean = latencies.iter().sum::<f64>() / latencies.len() as f64;
        println!(
            "\n{} phrases: latency mean {:.0} ms, median {:.0} ms, worst {:.0} ms",
            rows.len(),
            mean,
            latencies[latencies.len() / 2],
            latencies[latencies.len() - 1]
        );
    }

    if let Some(path) = &options.csv {
        let mut file = std::fs::File::create(path)
            .with_context(|| format!("cannot write {}", path.display()))?;
        writeln!(file, "clip,wait_ms,synth_ms,latency_ms,speech_ms,rtf,text")?;
        for row in &rows {
            writeln!(
                file,
                "{},{:.0},{:.0},{:.0},{:.0},{:.3},\"{}\"",
                row.clip,
                row.wait_ms,
                row.synth_ms,
                row.latency_ms(),
                row.speech_ms,
                row.rtf(),
                row.text.replace('"', "\"\"")
            )?;
        }
        println!("wrote {}", path.display());
    }
    Ok(())
}

/// Converts a clip to the pipeline's sample rate.
fn resample(samples: &[f32], from: u32) -> Result<Vec<f32>> {
    if from == SAMPLE_RATE {
        return Ok(samples.to_vec());
    }
    let resampler = sherpa_onnx::LinearResampler::create(from as i32, SAMPLE_RATE as i32)
        .context("could not convert the clip")?;
    Ok(resampler.resample(samples, true))
}
