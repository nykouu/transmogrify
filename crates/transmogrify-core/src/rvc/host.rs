//! Runs RVC voices in a process of its own, for the same reasons as
//! [`crate::qwen_host`].

use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context as _, Result};

use super::{library, Device, Listener, Manner, Runtime, Stream, Voice, FRAME};
use crate::pipes::{get_number, get_sound, get_text, put_number, put_sound, put_text, take_stdout};

/// First argument that turns the program into this host; the second is the
/// models folder.
const ARGUMENT: &str = "--rvc-host";
/// Loading includes preparing the graphics card, which is slow at first.
const LOAD_TIMEOUT: Duration = Duration::from_secs(120);
const PIECE_TIMEOUT: Duration = Duration::from_secs(5);
/// Lengths of a piece to choose from, in frames of 10 ms. Short ones mean
/// less delay, and more work.
const BLOCKS: [usize; 3] = [8, 16, 32];
/// Part of a piece's length that changing it may take; the rest is for the
/// game.
const BUSY: f32 = 0.75;

#[derive(Debug, PartialEq)]
enum Request {
    Voice {
        path: String,
        index: String,
    },
    Manner(Manner),
    Piece(Vec<f32>),
    /// Forget what was said.
    Reset,
}

#[derive(Debug, PartialEq)]
enum Reply {
    /// The voice is loaded: its sample rate, and the frames in a piece.
    Ready {
        rate: u32,
        block: u32,
    },
    Sound(Vec<f32>),
    Failed(String),
}

fn put_float(out: &mut impl Write, number: f32) -> io::Result<()> {
    put_number(out, number.to_bits())
}

fn get_float(input: &mut impl Read) -> io::Result<f32> {
    Ok(f32::from_bits(get_number(input)?))
}

impl Request {
    fn write(&self, out: &mut impl Write) -> io::Result<()> {
        match self {
            Self::Voice { path, index } => {
                put_number(out, 1)?;
                put_text(out, path)?;
                put_text(out, index)?;
            }
            Self::Manner(manner) => {
                put_number(out, 2)?;
                put_float(out, manner.pitch)?;
                put_float(out, manner.expression)?;
            }
            Self::Piece(samples) => {
                put_number(out, 3)?;
                put_sound(out, samples)?;
            }
            Self::Reset => put_number(out, 4)?,
        }
        out.flush()
    }

    fn read(input: &mut impl Read) -> io::Result<Self> {
        Ok(match get_number(input)? {
            1 => Self::Voice {
                path: get_text(input)?,
                index: get_text(input)?,
            },
            2 => Self::Manner(Manner {
                pitch: get_float(input)?,
                expression: get_float(input)?,
            }),
            3 => Self::Piece(get_sound(input)?),
            4 => Self::Reset,
            _ => return Err(io::Error::other("unknown request")),
        })
    }
}

impl Reply {
    fn write(&self, out: &mut impl Write) -> io::Result<()> {
        match self {
            Self::Ready { rate, block } => {
                put_number(out, 1)?;
                put_number(out, *rate)?;
                put_number(out, *block)?;
            }
            Self::Sound(samples) => {
                put_number(out, 2)?;
                put_sound(out, samples)?;
            }
            Self::Failed(message) => {
                put_number(out, 3)?;
                put_text(out, message)?;
            }
        }
        out.flush()
    }

    fn read(input: &mut impl Read) -> io::Result<Self> {
        Ok(match get_number(input)? {
            1 => Self::Ready {
                rate: get_number(input)?,
                block: get_number(input)?,
            },
            2 => Self::Sound(get_sound(input)?),
            3 => Self::Failed(get_text(input)?),
            _ => return Err(io::Error::other("unknown reply")),
        })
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
                log::error!("the RVC process stopped: {err:#}");
                1
            }
        };
        std::process::exit(code);
    }
}

/// Where to run: the graphics card, unless `TRANSMOGRIFY_RVC` is
/// `processor`, which is for tests.
pub(super) fn device() -> Device {
    match std::env::var("TRANSMOGRIFY_RVC").as_deref() {
        Ok("processor") => Device::Processor,
        _ => Device::Graphics,
    }
}

struct Host {
    root: PathBuf,
    runtime: Option<Runtime>,
    listener: Option<Listener>,
    voice: Option<(Voice, Stream)>,
    manner: Manner,
}

impl Host {
    /// Loads a voice and finds the shortest pieces it can keep up with.
    fn load(&mut self, path: &str, index: &str) -> Result<Reply> {
        self.voice = None;
        if self.runtime.is_none() {
            self.runtime = Some(Runtime::load(&library(&self.root), device())?);
        }
        let runtime = self.runtime.as_ref().context("no runtime")?;
        if self.listener.is_none() {
            self.listener = Some(Listener::load(runtime, &self.root)?);
        }
        let listener = self.listener.as_mut().context("no listener")?;
        let index = (!index.is_empty()).then(|| Path::new(index));
        let mut slowest = 0.0;
        for block in BLOCKS {
            let mut voice =
                Voice::load(runtime, listener, &self.root, Path::new(path), index, block)?;
            let took = rehearse(listener, &mut voice, self.manner)?;
            let length = block as f32 * 10.0;
            log::info!("pieces of {length} ms take {took:.0} ms");
            let last = block == BLOCKS[BLOCKS.len() - 1];
            if took < length * BUSY || (last && device() == Device::Processor) {
                let reply = Reply::Ready {
                    rate: voice.rate(),
                    block: block as u32,
                };
                let stream = Stream::new(&voice);
                self.voice = Some((voice, stream));
                return Ok(reply);
            }
            slowest = took;
        }
        bail!("this graphics card is too slow for RVC voices ({slowest:.0} ms)")
    }

    fn answer(&mut self, request: Request) -> Result<Option<Reply>> {
        match request {
            Request::Voice { path, index } => self.load(&path, &index).map(Some),
            Request::Manner(manner) => {
                self.manner = manner;
                Ok(None)
            }
            Request::Reset => {
                if let Some((voice, stream)) = &mut self.voice {
                    *stream = Stream::new(voice);
                }
                Ok(None)
            }
            Request::Piece(samples) => {
                let (Some(listener), Some((voice, stream))) = (&mut self.listener, &mut self.voice)
                else {
                    bail!("no voice is loaded");
                };
                let sound = stream.change(listener, voice, self.manner, &samples)?;
                Ok(Some(Reply::Sound(sound)))
            }
        }
    }
}

/// Changes something that resembles speech until the graphics card is ready
/// for it, and returns how long a piece usually takes then, in milliseconds.
fn rehearse(listener: &mut Listener, voice: &mut Voice, manner: Manner) -> Result<f32> {
    let mut stream = Stream::new(voice);
    let length = voice.block() * FRAME;
    let mut times = Vec::new();
    for piece in 0..14 {
        let samples: Vec<f32> = (0..length)
            .map(|n| {
                let turns = (piece * length + n) as f32 * 130.0 / 16_000.0;
                (1..9)
                    .map(|k| (turns * k as f32 * std::f32::consts::TAU).sin() / k as f32)
                    .sum::<f32>()
                    * 0.1
            })
            .collect();
        let started = Instant::now();
        stream.change(listener, voice, manner, &samples)?;
        if piece >= 5 {
            times.push(started.elapsed().as_secs_f32() * 1000.0);
        }
    }
    times.sort_by(f32::total_cmp);
    Ok(times[times.len() / 2])
}

fn host(root: &Path) -> Result<()> {
    // Whatever the libraries print must not end up between the replies.
    let mut out = BufWriter::new(take_stdout()?);
    let (sender, requests) = mpsc::channel();
    std::thread::spawn(move || {
        let mut input = BufReader::new(io::stdin());
        while let Ok(request) = Request::read(&mut input) {
            if sender.send(request).is_err() {
                break;
            }
        }
        // The app is gone, even if a voice is still being loaded.
        std::process::exit(0);
    });
    let mut host = Host {
        root: root.to_path_buf(),
        runtime: None,
        listener: None,
        voice: None,
        manner: Manner {
            pitch: 0.0,
            expression: 1.0,
        },
    };
    for request in requests {
        match host.answer(request) {
            Ok(Some(reply)) => reply.write(&mut out)?,
            Ok(None) => {}
            Err(err) => Reply::Failed(format!("{err:#}")).write(&mut out)?,
        }
    }
    Ok(())
}

/// RVC voices in their own process, which ends when this is dropped.
pub struct RemoteRvc {
    child: Child,
    requests: BufWriter<ChildStdin>,
    replies: mpsc::Receiver<Reply>,
    /// Samples at 16 kHz in a piece.
    piece: usize,
}

impl RemoteRvc {
    pub fn start(models_root: &Path) -> Result<Self> {
        let mut child = Command::new(transmogrify_plugins::host_program())
            .arg(ARGUMENT)
            .arg(models_root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .context("could not start the RVC process")?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            let _ = child.kill();
            let _ = child.wait();
            bail!("the RVC process has no pipes");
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
            piece: 0,
        })
    }

    fn send(&mut self, request: &Request) -> Result<()> {
        request
            .write(&mut self.requests)
            .context("the RVC process is gone")
    }

    /// Waits for an answer, unless `stop` says not to.
    fn receive(&mut self, patience: Duration, stop: &dyn Fn() -> bool) -> Result<Reply> {
        let started = Instant::now();
        loop {
            match self.replies.recv_timeout(Duration::from_millis(50)) {
                Ok(Reply::Failed(message)) => return Err(anyhow!(message)),
                Ok(reply) => return Ok(reply),
                Err(mpsc::RecvTimeoutError::Timeout) if stop() => bail!("stopped"),
                Err(mpsc::RecvTimeoutError::Timeout) if started.elapsed() > patience => {
                    bail!("the RVC process does not answer")
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => bail!("the RVC process is gone"),
            }
        }
    }

    /// Loads a voice and returns its sample rate.
    pub fn load(
        &mut self,
        path: &Path,
        index: Option<&Path>,
        stop: &dyn Fn() -> bool,
    ) -> Result<u32> {
        let text = |path: &Path| {
            let path = path.to_str().context("the folder’s name is not readable");
            path.map(str::to_string)
        };
        self.send(&Request::Voice {
            path: text(path)?,
            index: index.map(text).transpose()?.unwrap_or_default(),
        })?;
        match self.receive(LOAD_TIMEOUT, stop)? {
            Reply::Ready { rate, block } if rate > 0 && block > 0 => {
                self.piece = block as usize * FRAME;
                Ok(rate)
            }
            _ => bail!("the RVC process gave a wrong answer"),
        }
    }

    /// Samples at 16 kHz that [`RemoteRvc::change`] takes.
    pub fn piece(&self) -> usize {
        self.piece
    }

    pub fn set_manner(&mut self, manner: Manner) -> Result<()> {
        self.send(&Request::Manner(manner))
    }

    /// Forgets what was said.
    pub fn reset(&mut self) -> Result<()> {
        self.send(&Request::Reset)
    }

    /// Changes a piece of speech.
    pub fn change(&mut self, samples: Vec<f32>, stop: &dyn Fn() -> bool) -> Result<Vec<f32>> {
        self.send(&Request::Piece(samples))?;
        match self.receive(PIECE_TIMEOUT, stop)? {
            Reply::Sound(samples) => Ok(samples),
            _ => bail!("the RVC process gave a wrong answer"),
        }
    }
}

impl Drop for RemoteRvc {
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
        let requests = [
            Request::Voice {
                path: "/a/vóice.pth".into(),
                index: String::new(),
            },
            Request::Manner(Manner {
                pitch: -12.0,
                expression: 1.6,
            }),
            Request::Piece(vec![0.5, -1.0]),
            Request::Reset,
        ];
        let replies = [
            Reply::Ready {
                rate: 40_000,
                block: 8,
            },
            Reply::Sound(vec![0.25]),
            Reply::Failed("no".into()),
        ];
        let mut pipe = Vec::new();
        for request in &requests {
            request.write(&mut pipe).unwrap();
        }
        for reply in &replies {
            reply.write(&mut pipe).unwrap();
        }
        let mut input = pipe.as_slice();
        for request in &requests {
            assert_eq!(&Request::read(&mut input).unwrap(), request);
        }
        for reply in &replies {
            assert_eq!(&Reply::read(&mut input).unwrap(), reply);
        }
        assert!(Request::read(&mut input).is_err());
    }
}
