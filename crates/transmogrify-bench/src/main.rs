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
//! - **wait**: how long after the last word the phrase was committed
//!   (the pause detection or the hold-back of early commits),
//! - **synth**: time spent in the voice backend,
//! - **latency**: wait + synth, the delay a listener would notice,
//! - **rtf**: synthesis time divided by the length of the audio produced
//!   (below 1.0 means faster than real time).

use std::io::Write as _;
use std::path::PathBuf;
use std::time::Instant;

use anyhow::{anyhow, bail, Context as _, Result};
use transmogrify_core::models::{models_dir, DEFAULT_STT_MODEL};
use transmogrify_core::pipeline::Committer;
use transmogrify_core::stt::{SherpaStreaming, SpeechToText};
use transmogrify_core::tts::{ReferenceClip, VoiceBackend, VoiceModel, VoiceParams};

struct Options {
    clips: Vec<PathBuf>,
    models: PathBuf,
    csv: Option<PathBuf>,
    save: Option<PathBuf>,
    voice: VoiceParams,
    voice_model: VoiceModel,
    threads: i32,
}

const USAGE: &str = "\
Usage: transmogrify-bench [options] <clip.wav>...

Options:
  --models <dir>   Folder holding the models (default: the app's data folder)
  --csv <file>     Also write one row per phrase to a CSV file
  --save <dir>     Save each synthesized phrase as a WAV file to listen to
  --voice <name>   Voice model: pocket (default) or supertonic
  --sample <wav>   Voice sample to clone (pocket only)
  --speaker <n>    Built-in speaker number (supertonic only, default 0)
  --speed <x>      Speaking rate (default 1.0)
  --steps <n>      Refinement steps; fewer is faster and rougher
  --threads <n>    Threads per model (default 2)
";

fn parse_args() -> Result<Options> {
    let mut options = Options {
        clips: Vec::new(),
        models: models_dir(),
        csv: None,
        save: None,
        voice: VoiceParams::default(),
        voice_model: VoiceModel::Pocket,
        threads: 2,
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
                options.voice.reference = Some(std::sync::Arc::new(ReferenceClip::read(&path)?));
            }
            "--speaker" => {
                options.voice.speaker = value("--speaker")?.parse().context("--speaker")?
            }
            "--steps" => options.voice.steps = Some(value("--steps")?.parse().context("--steps")?),
            "--speed" => options.voice.speed = value("--speed")?.parse().context("--speed")?,
            "--threads" => options.threads = value("--threads")?.parse().context("--threads")?,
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
    let options = parse_args()?;
    let stt_dir = options.models.join(DEFAULT_STT_MODEL);
    let voice_dir = options.models.join(options.voice_model.folder());
    for dir in [&stt_dir, &voice_dir] {
        if !dir.is_dir() {
            bail!(
                "model not found: {} (run scripts/fetch-models.sh)",
                dir.display()
            );
        }
    }

    let started = Instant::now();
    let mut stt = SherpaStreaming::load(&stt_dir, options.threads)?;
    let mut voice = options.voice_model.load(&voice_dir, options.threads)?;
    println!(
        "models loaded in {:.1} s ({} voice with {} built-in speakers, {} threads each)\n",
        started.elapsed().as_secs_f64(),
        options.voice_model.id(),
        voice.capabilities().speakers,
        options.threads
    );

    let mut rows = Vec::new();
    for clip in &options.clips {
        let name = clip
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let wave = transmogrify_core::wav::read(clip)?;
        let rate = wave.sample_rate;
        // A second of silence at the end lets the recognizer hear the final pause.
        let mut samples = wave.samples.clone();
        samples.extend(std::iter::repeat_n(0.0, rate as usize));
        let clip_secs = f64::from(wave.seconds());

        let mut committer = Committer::default();
        let mut listen_secs = 0.0;
        let first_row = rows.len();
        // 20 ms chunks, as the live pipeline feeds them.
        for chunk in samples.chunks(rate as usize / 50) {
            let t = Instant::now();
            let hypothesis = stt.accept(rate, chunk);
            listen_secs += t.elapsed().as_secs_f64();
            let Some(hypothesis) = hypothesis else {
                continue;
            };
            let Some(text) = committer.update(&hypothesis) else {
                continue;
            };

            let t = Instant::now();
            let audio = voice.synthesize(&text, &options.voice)?;
            let synth_ms = t.elapsed().as_secs_f64() * 1000.0;
            if let Some(dir) = &options.save {
                std::fs::create_dir_all(dir)
                    .with_context(|| format!("cannot create {}", dir.display()))?;
                let stem = clip.file_stem().unwrap_or_default().to_string_lossy();
                let path = dir.join(format!("{stem}-{:02}.wav", rows.len() - first_row + 1));
                transmogrify_core::wav::write(&path, &audio, voice.sample_rate())?;
            }
            rows.push(PhraseRow {
                clip: name.clone(),
                text,
                wait_ms: f64::from(hypothesis.seconds_since_last_word) * 1000.0,
                synth_ms,
                speech_ms: audio.len() as f64 / f64::from(voice.sample_rate()) * 1000.0,
            });
        }

        println!(
            "{name}: {clip_secs:.1} s of audio, recognition took {listen_secs:.2} s (rtf {:.2})",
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
