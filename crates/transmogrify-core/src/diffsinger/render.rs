//! Runs a DiffSinger bank's networks: the variance model (breath and
//! tension, where the bank has one), the acoustic model (a mel spectrogram)
//! and the vocoder (sound).
//!
//! Each network is given what it asks for, by the names of its inputs, so
//! banks made with different options all work; what this cannot know is
//! left neutral.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context as _, Result};
use ort::session::{Session, SessionInputValue};
use ort::value::TensorElementType;
use ort::value::{Tensor, ValueType};

use super::{inside, read_config, read_phonemes, read_small, vocoder_folder, Config, Score};
use super::{VocoderConfig, SILENCE};
use crate::rvc::{ort, Runtime};

/// Steps of the diffusion: fewer are faster and rougher. These are what
/// OpenUtau's users are told to use.
const ACOUSTIC_STEPS: i64 = 20;
const VARIANCE_STEPS: i64 = 10;
/// Most mel bins a vocoder may have, as OpenUtau allows.
pub(crate) const MAX_MEL_BINS: usize = 255;

/// A network with the names of the phonemes and languages it knows.
struct Model {
    session: Session,
    phonemes: HashMap<String, i64>,
    languages: HashMap<String, i64>,
}

impl Model {
    fn open(
        runtime: &Runtime,
        bank: &Path,
        folder: &Path,
        config: &Config,
        file: &str,
    ) -> Result<Self> {
        let session = runtime.open(&inside(bank, folder, file)?)?;
        let phonemes = read_phonemes(&inside(bank, folder, &config.phonemes)?)?;
        let languages = match &config.languages {
            Some(file) => serde_json::from_str(&read_small(&inside(bank, folder, file)?)?)
                .context("cannot read the voicebank's languages")?,
            None => HashMap::new(),
        };
        Ok(Self {
            session,
            phonemes,
            languages,
        })
    }

    fn tokens(&self, score: &Score) -> Result<(Vec<i64>, Vec<i64>)> {
        let mut tokens = Vec::new();
        let mut languages = Vec::new();
        for name in &score.phonemes {
            tokens.push(
                *self
                    .phonemes
                    .get(name)
                    .ok_or_else(|| anyhow!("the voicebank has no phoneme {name}"))?,
            );
            let language = name.split_once('/').map_or("", |(l, _)| l);
            languages.push(self.languages.get(language).copied().unwrap_or(0));
        }
        Ok((tokens, languages))
    }

    /// The model's inputs: name, element type and number of dimensions.
    fn inputs(&self) -> Vec<(String, TensorElementType, usize)> {
        self.session
            .inputs()
            .iter()
            .filter_map(|input| match input.dtype() {
                ValueType::Tensor { ty, shape, .. } => {
                    Some((input.name().to_string(), *ty, shape.len()))
                }
                _ => None,
            })
            .collect()
    }
}

/// Inputs being put together.
#[derive(Default)]
struct Inputs(Vec<(String, SessionInputValue<'static>)>);

impl Inputs {
    fn add<T>(&mut self, name: &str, shape: Vec<i64>, values: Vec<T>) -> Result<()>
    where
        T: ort::value::PrimitiveTensorElementType + std::fmt::Debug + Clone + 'static,
    {
        let tensor = Tensor::from_array((shape, values)).map_err(ort)?;
        self.0.push((name.to_string(), tensor.into()));
        Ok(())
    }

    /// One row of numbers per phoneme or frame.
    fn row<T>(&mut self, name: &str, values: Vec<T>) -> Result<()>
    where
        T: ort::value::PrimitiveTensorElementType + std::fmt::Debug + Clone + 'static,
    {
        let length = values.len() as i64;
        self.add(name, vec![1, length], values)
    }

    /// A single number, with as many dimensions as the model wants.
    fn single<T>(&mut self, name: &str, dimensions: usize, value: T) -> Result<()>
    where
        T: ort::value::PrimitiveTensorElementType + std::fmt::Debug + Clone + 'static,
    {
        self.add(name, vec![1; dimensions], vec![value])
    }
}

/// A network's outputs by name: shape and numbers.
type Outputs = HashMap<String, (Vec<i64>, Vec<f32>)>;

fn run(session: &mut Session, inputs: Inputs) -> Result<Outputs> {
    let outputs = session.run(inputs.0).map_err(ort)?;
    let mut out = HashMap::new();
    for (name, value) in outputs.iter() {
        if let Ok((shape, values)) = value.try_extract_tensor::<f32>() {
            out.insert(name.to_string(), (shape.to_vec(), values.to_vec()));
        }
    }
    Ok(out)
}

/// How the diffusion is told how far to go.
struct Acceleration {
    continuous: bool,
    variable_depth: bool,
    max_depth: f64,
}

impl Acceleration {
    fn add(
        &self,
        inputs: &mut Inputs,
        wanted: &[(String, TensorElementType, usize)],
        steps: i64,
    ) -> Result<()> {
        let dims = |name: &str| wanted.iter().find(|(n, ..)| n == name).map(|w| w.2);
        if self.continuous {
            if let Some(d) = dims("depth") {
                inputs.single("depth", d, self.max_depth as f32)?;
            }
            if let Some(d) = dims("steps") {
                inputs.single("steps", d, steps)?;
            }
            return Ok(());
        }
        // Steps out of 1000, in a stride that divides it.
        let mut speedup = (1000 / steps).max(1);
        if self.variable_depth {
            let depth = (self.max_depth * 1000.0).round() as i64;
            speedup = (depth / steps).max(1);
            if let Some(d) = dims("depth") {
                inputs.single("depth", d, depth / speedup * speedup)?;
            }
        } else {
            while 1000 % speedup != 0 && speedup > 1 {
                speedup -= 1;
            }
        }
        if let Some(d) = dims("speedup") {
            inputs.single("speedup", d, speedup)?;
        }
        Ok(())
    }
}

/// The duration model: how long each sound should be.
struct Durations {
    linguistic: Model,
    model: Session,
}

struct Variance {
    linguistic: Model,
    variance: Session,
    config: Config,
    /// The curves it predicts, in the order of `retake`.
    predicts: Vec<&'static str>,
}

/// The networks of one bank.
pub(super) struct Renderer {
    pub folder: PathBuf,
    acoustic: Model,
    acceleration: Acceleration,
    variance: Option<Variance>,
    durations: Option<Durations>,
    vocoder: Session,
    /// Mel spectrograms are multiplied by this between the two.
    mel_scale: f32,
    speaker: Option<Vec<f32>>,
    hidden: usize,
    pub rate: u32,
}

/// Each word's frames shared out between its sounds as `wanted` has them;
/// every sound keeps at least one frame.
fn reshare(durations: &[i64], wanted: &[f32], words: &[usize]) -> Vec<i64> {
    let mut out = Vec::with_capacity(durations.len());
    let mut at = 0;
    for &count in words {
        let have = &durations[at..at + count];
        let want = &wanted[at..at + count];
        let total: i64 = have.iter().sum();
        let weight: f32 = want.iter().map(|w| w.max(0.1)).sum();
        if count < 2 || total < count as i64 || weight <= 0.0 {
            out.extend_from_slice(have);
        } else {
            // Rounded where the running total falls, so that it adds up.
            let spare = (total - count as i64) as f32;
            let mut done = 0.0f32;
            let mut given = 0i64;
            for w in want {
                done += w.max(0.1) / weight * spare;
                let upto = done.round() as i64;
                out.push(1 + upto - given);
                given = upto;
            }
        }
        at += count;
    }
    out
}

/// Vowels, which begin a word for models that are given words.
fn is_vowel(name: &str) -> bool {
    let phone = name.rsplit('/').next().unwrap_or(name);
    name == SILENCE
        || name == "AP"
        || crate::utau::phonemes::is_vowel(phone)
        || matches!(phone, "a" | "i" | "u" | "e" | "o" | "N" | "ax" | "ah")
}

impl Renderer {
    pub fn open(runtime: &Runtime, bank: &Path) -> Result<Self> {
        let config = read_config(bank)?;
        let acoustic_file = config.acoustic.clone().context("no acoustic model")?;
        let acoustic = Model::open(runtime, bank, bank, &config, &acoustic_file)?;

        let vocoder_dir = vocoder_folder(bank, &config)?;
        let vocoder_config: VocoderConfig =
            serde_yaml_ng::from_str(&read_small(&vocoder_dir.join("vocoder.yaml"))?)
                .context("cannot read the vocoder's settings")?;
        if vocoder_config.num_mel_bins == 0 || vocoder_config.num_mel_bins > MAX_MEL_BINS {
            bail!("the vocoder's settings are wrong");
        }
        let vocoder = runtime.open(&inside(bank, &vocoder_dir, &vocoder_config.model)?)?;
        let mel_scale = match (config.mel_base.as_str(), vocoder_config.mel_base.as_str()) {
            (a, b) if a == b => 1.0,
            ("10", "e") => std::f32::consts::LN_10,
            ("e", "10") => std::f32::consts::LOG10_E,
            _ => bail!("the vocoder's mel spectrogram is of another kind"),
        };

        let variance_dir = bank.join("dsvariance");
        let variance = if variance_dir.join("dsconfig.yaml").is_file() {
            let config = read_config(&variance_dir)?;
            let linguistic = Model::open(
                runtime,
                bank,
                &variance_dir,
                &config,
                config
                    .linguistic
                    .as_deref()
                    .context("no linguistic model")?,
            )?;
            let variance = runtime.open(&inside(
                bank,
                &variance_dir,
                config.variance.as_deref().context("no variance model")?,
            )?)?;
            let predicts = [
                (config.predict_energy, "energy"),
                (config.predict_breathiness, "breathiness"),
                (config.predict_voicing, "voicing"),
                (config.predict_tension, "tension"),
            ]
            .into_iter()
            .filter_map(|(on, name)| on.then_some(name))
            .collect();
            Some(Variance {
                linguistic,
                variance,
                config,
                predicts,
            })
        } else {
            None
        };

        let duration_dir = bank.join("dsdur");
        let durations = if duration_dir.join("dsconfig.yaml").is_file() {
            let config = read_config(&duration_dir)?;
            match (&config.linguistic, &config.dur) {
                (Some(linguistic), Some(dur)) => Some(Durations {
                    linguistic: Model::open(runtime, bank, &duration_dir, &config, linguistic)?,
                    model: runtime.open(&inside(bank, &duration_dir, dur)?)?,
                }),
                _ => None,
            }
        } else {
            None
        };

        // The first speaker, for banks with several.
        let speaker = match config.speakers.as_ref().and_then(|s| s.first()) {
            Some(name) => {
                let path = inside(bank, bank, &format!("{name}.emb"))?;
                let bytes = std::fs::read(&path)
                    .with_context(|| format!("cannot read {}", path.display()))?;
                let (values, _) = bytes.as_chunks::<4>();
                let values: Vec<f32> = values.iter().map(|b| f32::from_le_bytes(*b)).collect();
                if values.len() != config.hidden_size {
                    bail!("the speaker does not fit the voicebank");
                }
                Some(values)
            }
            None => None,
        };
        Ok(Self {
            folder: bank.to_path_buf(),
            acoustic,
            acceleration: Acceleration {
                continuous: config.use_continuous_acceleration,
                variable_depth: config.use_variable_depth,
                max_depth: if config.use_continuous_acceleration {
                    config.max_depth
                } else {
                    config.max_depth / 1000.0
                },
            },
            variance,
            durations,
            vocoder,
            mel_scale,
            speaker,
            hidden: config.hidden_size,
            rate: vocoder_config.sample_rate,
        })
    }

    fn speaker(&self, frames: usize) -> Option<Vec<f32>> {
        let one = self.speaker.as_ref()?;
        Some(
            one.iter()
                .copied()
                .cycle()
                .take(one.len() * frames)
                .collect(),
        )
    }

    /// Breath, tension and the like as the variance model has them.
    fn variance(&mut self, score: &Score, frames: usize) -> Result<HashMap<String, Vec<f32>>> {
        let speaker = self.speaker(frames);
        let hidden = self.hidden as i64;
        let Some(variance) = self.variance.as_mut() else {
            return Ok(HashMap::new());
        };
        let (tokens, languages) = variance.linguistic.tokens(score)?;
        let wanted = variance.linguistic.inputs();
        let has = |w: &[(String, TensorElementType, usize)], name: &str| {
            w.iter().any(|(n, ..)| n == name)
        };
        let mut inputs = Inputs::default();
        inputs.row("tokens", tokens)?;
        if has(&wanted, "languages") {
            inputs.row("languages", languages)?;
        }
        if variance.config.predict_dur && has(&wanted, "word_div") {
            // Words: a vowel and the consonants after it.
            let mut division = Vec::new();
            let mut length = Vec::new();
            for (name, duration) in score.phonemes.iter().zip(&score.durations) {
                let starts = division.is_empty() || is_vowel(name);
                if starts {
                    division.push(1i64);
                    length.push(*duration);
                } else {
                    *division.last_mut().unwrap() += 1;
                    *length.last_mut().unwrap() += duration;
                }
            }
            inputs.row("word_div", division)?;
            inputs.row("word_dur", length)?;
        } else {
            inputs.row("ph_dur", score.durations.clone())?;
        }
        let linguistic = run(&mut variance.linguistic.session, inputs)?;
        let (shape, encoded) = linguistic
            .get("encoder_out")
            .context("the linguistic model gave nothing")?
            .clone();

        let wanted: Vec<String> = variance
            .variance
            .inputs()
            .iter()
            .map(|i| i.name().to_string())
            .collect();
        let dims: Vec<(String, TensorElementType, usize)> = variance
            .variance
            .inputs()
            .iter()
            .filter_map(|i| match i.dtype() {
                ValueType::Tensor { ty, shape, .. } => {
                    Some((i.name().to_string(), *ty, shape.len()))
                }
                _ => None,
            })
            .collect();
        let mut inputs = Inputs::default();
        inputs.add("encoder_out", shape, encoded)?;
        inputs.row("ph_dur", score.durations.clone())?;
        let midi: Vec<f32> = score
            .f0
            .iter()
            .map(|hz| 69.0 + 12.0 * (hz.max(1.0) / 440.0).log2())
            .collect();
        inputs.row("pitch", midi)?;
        for name in &variance.predicts {
            inputs.row(name, vec![0f32; frames])?;
        }
        inputs.add(
            "retake",
            vec![1, frames as i64, variance.predicts.len() as i64],
            vec![true; frames * variance.predicts.len()],
        )?;
        if let Some(speaker) = speaker.filter(|_| wanted.iter().any(|n| n == "spk_embed")) {
            inputs.add("spk_embed", vec![1, frames as i64, hidden], speaker)?;
        }
        Acceleration {
            continuous: variance.config.use_continuous_acceleration,
            variable_depth: false,
            max_depth: 0.0,
        }
        .add(&mut inputs, &dims, VARIANCE_STEPS)?;
        let predicted = run(&mut variance.variance, inputs)?;
        Ok(variance
            .predicts
            .iter()
            .filter_map(|name| {
                let (_, values) = predicted.get(&format!("{name}_pred"))?;
                Some((name.to_string(), values.clone()))
            })
            .collect())
    }

    /// How long the bank would make each sound, shared out within each word
    /// so that the words keep their times.
    fn durations(&mut self, score: &Score) -> Result<Option<Vec<i64>>> {
        let words = &score.words;
        if words.iter().sum::<usize>() != score.phonemes.len() || words.is_empty() {
            return Ok(None);
        }
        let speaker = self.speaker.clone();
        let hidden = self.hidden as i64;
        let Some(durations) = self.durations.as_mut() else {
            return Ok(None);
        };
        // The model's own words: each vowel (or silence) with the
        // consonants after it, up to the next one.
        let mut division = Vec::new();
        let mut length = Vec::new();
        for (name, duration) in score.phonemes.iter().zip(&score.durations) {
            if division.is_empty() || is_vowel(name) {
                division.push(1i64);
                length.push(*duration);
            } else {
                *division.last_mut().expect("not empty") += 1;
                *length.last_mut().expect("not empty") += duration;
            }
        }
        let (tokens, languages) = durations.linguistic.tokens(score)?;
        let count = tokens.len();
        let wanted = durations.linguistic.inputs();
        let mut inputs = Inputs::default();
        inputs.row("tokens", tokens)?;
        if wanted.iter().any(|(n, ..)| n == "languages") {
            inputs.row("languages", languages)?;
        }
        inputs.row("word_div", division.clone())?;
        inputs.row("word_dur", length.clone())?;
        let outputs = durations.linguistic.session.run(inputs.0).map_err(ort)?;
        let (shape, encoded) = outputs["encoder_out"]
            .try_extract_tensor::<f32>()
            .map_err(ort)?;
        let (_, masks) = outputs["x_masks"]
            .try_extract_tensor::<bool>()
            .map_err(ort)?;
        let (shape, encoded, masks) = (shape.to_vec(), encoded.to_vec(), masks.to_vec());
        drop(outputs);

        // The note each sound is sung on.
        let mut midi = Vec::with_capacity(count);
        let mut frame = 0usize;
        for duration in &score.durations {
            let hz = score
                .f0
                .get(frame + *duration as usize / 2)
                .copied()
                .unwrap_or(220.0);
            midi.push((69.0 + 12.0 * (hz.max(1.0) / 440.0).log2()).round() as i64);
            frame += *duration as usize;
        }
        let names: Vec<String> = durations
            .model
            .inputs()
            .iter()
            .map(|i| i.name().to_string())
            .collect();
        let mut inputs = Inputs::default();
        inputs.add("encoder_out", shape, encoded)?;
        inputs.add("x_masks", vec![1, count as i64], masks)?;
        inputs.row("ph_midi", midi)?;
        if names.iter().any(|n| n == "word_div") {
            inputs.row("word_div", division)?;
            inputs.row("word_dur", length)?;
        }
        if names.iter().any(|n| n == "spk_embed") {
            let one = speaker.context("the voicebank needs a speaker")?;
            let all: Vec<f32> = one
                .iter()
                .copied()
                .cycle()
                .take(one.len() * count)
                .collect();
            inputs.add("spk_embed", vec![1, count as i64, hidden], all)?;
        }
        let predicted = run(&mut durations.model, inputs)?;
        let (_, predicted) = predicted
            .get("ph_dur_pred")
            .or_else(|| predicted.values().next())
            .context("the duration model gave nothing")?;
        if predicted.len() != count {
            return Ok(None);
        }
        Ok(Some(reshare(&score.durations, predicted, words)))
    }

    /// Sings a score; the sound starts with the silence before it.
    pub fn render(&mut self, score: &Score) -> Result<Vec<f32>> {
        let mut score = score.clone();
        match self.durations(&score) {
            Ok(Some(durations)) => score.durations = durations,
            Ok(None) => {}
            Err(err) => log::warn!("the voicebank's durations: {err:#}"),
        }
        let score = &score;
        let frames: usize = score.durations.iter().sum::<i64>() as usize;
        if frames != score.f0.len() || score.phonemes.len() != score.durations.len() {
            bail!("the score does not add up");
        }
        let wanted = self.acoustic.inputs();
        let needs = |name: &str| wanted.iter().any(|(n, ..)| n == name);
        let curves = if ["energy", "breathiness", "voicing", "tension"]
            .iter()
            .any(|c| needs(c))
        {
            self.variance(score, frames)?
        } else {
            HashMap::new()
        };
        let (tokens, languages) = self.acoustic.tokens(score)?;
        let mut inputs = Inputs::default();
        inputs.row("tokens", tokens)?;
        if needs("languages") {
            inputs.row("languages", languages)?;
        }
        inputs.row("durations", score.durations.clone())?;
        inputs.row("f0", score.f0.clone())?;
        for curve in ["energy", "breathiness", "voicing", "tension"] {
            if needs(curve) {
                let values = curves
                    .get(curve)
                    .filter(|v| v.len() == frames)
                    .cloned()
                    .with_context(|| {
                        format!("the voicebank needs {curve}, which it cannot predict")
                    })?;
                inputs.row(curve, values)?;
            }
        }
        if needs("gender") {
            inputs.row("gender", vec![0f32; frames])?;
        }
        if needs("velocity") {
            inputs.row("velocity", vec![1f32; frames])?;
        }
        if needs("spk_embed") {
            let speaker = self
                .speaker(frames)
                .context("the voicebank needs a speaker")?;
            inputs.add(
                "spk_embed",
                vec![1, frames as i64, self.hidden as i64],
                speaker,
            )?;
        }
        self.acceleration
            .add(&mut inputs, &wanted, ACOUSTIC_STEPS)?;
        let acoustic = run(&mut self.acoustic.session, inputs)?;
        let (shape, mut mel) = acoustic
            .get("mel")
            .or_else(|| acoustic.values().next())
            .context("the acoustic model gave nothing")?
            .clone();
        if self.mel_scale != 1.0 {
            mel.iter_mut().for_each(|m| *m *= self.mel_scale);
        }

        let mut inputs = Inputs::default();
        inputs.add("mel", shape, mel)?;
        inputs.row("f0", score.f0.clone())?;
        let sound = run(&mut self.vocoder, inputs)?;
        let (_, samples) = sound
            .get("waveform")
            .or_else(|| sound.values().next())
            .context("the vocoder gave nothing")?;
        Ok(samples.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_keep_their_frames() {
        let durations = [8, 6, 13, 6, 20, 8];
        let wanted = [5.0, 2.0, 9.0, 4.0, 3.0, 5.0];
        let words = [1, 3, 1, 1];
        let shared = reshare(&durations, &wanted, &words);
        assert_eq!(shared[0], 8);
        assert_eq!(shared[1..4].iter().sum::<i64>(), 25);
        assert_eq!(shared[1..4], [4, 14, 7]);
        assert_eq!(shared[4..], [20, 8]);
    }
}
