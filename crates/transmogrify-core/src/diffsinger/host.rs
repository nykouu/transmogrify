//! Runs DiffSinger banks in a process of their own, for the same reasons as
//! [`crate::qwen_host`]: ONNX Runtime is loaded there, as for RVC voices,
//! and not beside the speech recognition's.

use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use anyhow::{anyhow, bail, Context as _, Result};

use super::render::Renderer;
use super::Score;
use crate::pipes::{get_number, get_sound, get_text, put_number, put_sound, put_text, take_stdout};
use crate::rvc::{library, Device, Runtime};

/// First argument that turns the program into this host; the second is the
/// models folder, where ONNX Runtime is.
const ARGUMENT: &str = "--diffsinger-host";
/// Loading a bank reads some hundreds of megabytes; singing a long sentence
/// on a slow processor takes a while too.
const TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Debug, PartialEq)]
enum Request {
    Sing { bank: String, score: Score },
}

#[derive(Debug, PartialEq)]
enum Reply {
    Sound { rate: u32, samples: Vec<f32> },
    Failed(String),
}

impl Request {
    fn write(&self, out: &mut impl Write) -> io::Result<()> {
        match self {
            Self::Sing { bank, score } => {
                put_number(out, 1)?;
                put_text(out, bank)?;
                put_text(
                    out,
                    &serde_json::to_string(score).map_err(io::Error::other)?,
                )?;
            }
        }
        out.flush()
    }

    fn read(input: &mut impl Read) -> io::Result<Self> {
        match get_number(input)? {
            1 => Ok(Self::Sing {
                bank: get_text(input)?,
                score: serde_json::from_str(&get_text(input)?).map_err(io::Error::other)?,
            }),
            _ => Err(io::Error::other("unknown request")),
        }
    }
}

impl Reply {
    fn write(&self, out: &mut impl Write) -> io::Result<()> {
        match self {
            Self::Sound { rate, samples } => {
                put_number(out, 1)?;
                put_number(out, *rate)?;
                put_sound(out, samples)?;
            }
            Self::Failed(message) => {
                put_number(out, 2)?;
                put_text(out, message)?;
            }
        }
        out.flush()
    }

    fn read(input: &mut impl Read) -> io::Result<Self> {
        match get_number(input)? {
            1 => Ok(Self::Sound {
                rate: get_number(input)?,
                samples: get_sound(input)?,
            }),
            2 => Ok(Self::Failed(get_text(input)?)),
            _ => Err(io::Error::other("unknown reply")),
        }
    }
}

/// Runs the host if the program was started as one, and does not return in
/// that case.
pub fn run_if_requested() {
    let mut args = std::env::args_os().skip(1);
    if args.next().is_some_and(|arg| arg == ARGUMENT) {
        let root = PathBuf::from(args.next().unwrap_or_default());
        let code = match host(&root) {
            Ok(()) => 0,
            Err(err) => {
                log::error!("the DiffSinger process stopped: {err:#}");
                1
            }
        };
        std::process::exit(code);
    }
}

/// Where the networks run: the processor, which every bank's networks work
/// on; `TRANSMOGRIFY_DIFFSINGER=graphics` tries the graphics card.
fn device() -> Device {
    match std::env::var("TRANSMOGRIFY_DIFFSINGER").as_deref() {
        Ok("graphics") => Device::Graphics,
        _ => Device::Processor,
    }
}

/// Sings, keeping the last bank's networks.
pub(crate) struct Singer {
    runtime: Runtime,
    renderer: Option<Renderer>,
}

impl Singer {
    pub(crate) fn new(models_root: &Path) -> Result<Self> {
        Ok(Self {
            runtime: Runtime::load(&library(models_root), device())?,
            renderer: None,
        })
    }

    pub(crate) fn sing(&mut self, bank: &Path, score: &Score) -> Result<(u32, Vec<f32>)> {
        if self.renderer.as_ref().is_none_or(|r| r.folder != bank) {
            self.renderer = None;
            self.renderer = Some(Renderer::open(&self.runtime, bank)?);
        }
        let renderer = self.renderer.as_mut().expect("just opened");
        Ok((renderer.rate, renderer.render(score)?))
    }
}

fn host(root: &Path) -> Result<()> {
    let mut out = BufWriter::new(take_stdout()?);
    let mut input = BufReader::new(io::stdin());
    let mut singer: Option<Singer> = None;
    // The app is gone when its end of the pipe is.
    while let Ok(request) = Request::read(&mut input) {
        let Request::Sing { bank, score } = request;
        let reply = (|| {
            if singer.is_none() {
                singer = Some(Singer::new(root)?);
            }
            let singer = singer.as_mut().expect("made above");
            singer.sing(Path::new(&bank), &score)
        })();
        match reply {
            Ok((rate, samples)) => Reply::Sound { rate, samples }.write(&mut out)?,
            Err(err) => Reply::Failed(format!("{err:#}")).write(&mut out)?,
        }
    }
    Ok(())
}

/// The DiffSinger process, which ends when this is dropped.
pub struct RemoteSinger {
    child: Child,
    requests: BufWriter<ChildStdin>,
    replies: mpsc::Receiver<Reply>,
}

impl RemoteSinger {
    pub fn start(models_root: &Path) -> Result<Self> {
        if !library(models_root).is_file() {
            bail!("DiffSinger voicebanks need ONNX Runtime, which comes with RVC voices: set up RVC first");
        }
        let mut child = Command::new(transmogrify_plugins::host_program())
            .arg(ARGUMENT)
            .arg(models_root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .context("could not start the DiffSinger process")?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            let _ = child.kill();
            let _ = child.wait();
            bail!("the DiffSinger process has no pipes");
        };
        let (sender, replies) = mpsc::channel();
        std::thread::spawn(move || {
            let mut input = BufReader::new(stdout);
            while let Ok(reply) = Reply::read(&mut input) {
                if sender.send(reply).is_err() {
                    break;
                }
            }
        });
        Ok(Self {
            child,
            requests: BufWriter::new(stdin),
            replies,
        })
    }

    /// Sings a score with a bank; returns the sample rate and the sound.
    pub fn sing(&mut self, bank: &Path, score: Score) -> Result<(u32, Vec<f32>)> {
        let request = Request::Sing {
            bank: bank.to_string_lossy().into_owned(),
            score,
        };
        request
            .write(&mut self.requests)
            .context("the DiffSinger process is gone")?;
        match self.replies.recv_timeout(TIMEOUT) {
            Ok(Reply::Sound { rate, samples }) => Ok((rate, samples)),
            Ok(Reply::Failed(message)) => Err(anyhow!(message)),
            Err(mpsc::RecvTimeoutError::Timeout) => bail!("the DiffSinger process does not answer"),
            Err(mpsc::RecvTimeoutError::Disconnected) => bail!("the DiffSinger process is gone"),
        }
    }
}

impl Drop for RemoteSinger {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_survive_the_pipe() {
        let request = Request::Sing {
            bank: "/a/bänk".into(),
            score: Score {
                phonemes: vec!["SP".into(), "en/aa".into()],
                durations: vec![8, 3],
                f0: vec![220.0; 11],
                words: vec![1, 1],
            },
        };
        let mut bytes = Vec::new();
        request.write(&mut bytes).unwrap();
        assert_eq!(Request::read(&mut bytes.as_slice()).unwrap(), request);
        for reply in [
            Reply::Sound {
                rate: 44_100,
                samples: vec![0.5, -0.25],
            },
            Reply::Failed("no".into()),
        ] {
            let mut bytes = Vec::new();
            reply.write(&mut bytes).unwrap();
            assert_eq!(Reply::read(&mut bytes.as_slice()).unwrap(), reply);
        }
    }

    /// Sings with a real bank, on this machine's ONNX Runtime:
    /// `DIFFSINGER_BANK`, `TRANSMOGRIFY_MODELS`, `DIFFSINGER_OUT`.
    #[test]
    #[ignore]
    fn sings_hello() {
        let bank = PathBuf::from(std::env::var("DIFFSINGER_BANK").unwrap());
        let models = PathBuf::from(std::env::var("TRANSMOGRIFY_MODELS").unwrap());
        let mut singer = Singer::new(&models).unwrap();
        let score = Score {
            phonemes: ["SP", "hh", "en/ah", "en/l", "en/ow", "SP"]
                .map(String::from)
                .to_vec(),
            durations: vec![8, 4, 6, 5, 18, 8],
            f0: vec![220.0; 49],
            words: vec![1, 4, 1],
        };
        let started = std::time::Instant::now();
        let (rate, samples) = singer.sing(&bank, &score).unwrap();
        println!(
            "{} samples at {rate} in {:?}",
            samples.len(),
            started.elapsed()
        );
        assert_eq!(rate, 44_100);
        assert!(samples.len() >= 49 * 512);
        if let Ok(out) = std::env::var("DIFFSINGER_OUT") {
            crate::wav::write(Path::new(&out), &samples, rate).unwrap();
        }
    }
}
