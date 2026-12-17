//! Runs [`Qwen`] in a process of its own.
//!
//! Graphics drivers keep hundreds of megabytes for as long as the process
//! that used them lives, and take it down with them when they crash. So the
//! same program is started again with [`ARGUMENT`], and ended as soon as no
//! voice needs it. The two talk over pipes: numbers are little-endian, text
//! and sound come after their length.

use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

use anyhow::{anyhow, bail, Context as _, Result};

use crate::qwen::Qwen;
use crate::tts::{ReferenceClip, VoiceBackend, VoiceCaps, VoiceParams};

/// First argument that turns the program into this host; the second is the
/// models folder.
const ARGUMENT: &str = "--qwen-host";
/// Loading takes a second or two; this long means it never will.
const LOAD_TIMEOUT: Duration = Duration::from_secs(60);
/// Longest silence of the host while it speaks.
const SPEAK_TIMEOUT: Duration = Duration::from_secs(20);
/// Nothing sent is nearly this long; larger lengths are garbage.
const MAX_LENGTH: usize = 64 * 1024 * 1024;

/// What the host is asked to do.
#[derive(Debug, PartialEq)]
enum Request {
    /// Gets a voice ready. The same number always means the same voice.
    Voice {
        id: u32,
        sample_rate: u32,
        samples: Vec<f32>,
        text: String,
    },
    Speak {
        voice: u32,
        text: String,
    },
    /// Stop speaking.
    Cancel,
}

/// What it answers. `Done` ends the answer to everything but `Cancel`.
#[derive(Debug, PartialEq)]
enum Reply {
    Sound(Vec<f32>),
    Done(Result<(), String>),
}

fn put_number(out: &mut impl Write, number: u32) -> io::Result<()> {
    out.write_all(&number.to_le_bytes())
}

fn put_text(out: &mut impl Write, text: &str) -> io::Result<()> {
    put_number(out, text.len() as u32)?;
    out.write_all(text.as_bytes())
}

fn put_sound(out: &mut impl Write, samples: &[f32]) -> io::Result<()> {
    put_number(out, samples.len() as u32)?;
    let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
    out.write_all(&bytes)
}

fn get_number(input: &mut impl Read) -> io::Result<u32> {
    let mut bytes = [0; 4];
    input.read_exact(&mut bytes)?;
    Ok(u32::from_le_bytes(bytes))
}

fn get_bytes(input: &mut impl Read, unit: usize) -> io::Result<Vec<u8>> {
    let length = get_number(input)? as usize * unit;
    if length > MAX_LENGTH {
        return Err(io::Error::other("impossible length"));
    }
    let mut bytes = vec![0; length];
    input.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn get_text(input: &mut impl Read) -> io::Result<String> {
    Ok(String::from_utf8_lossy(&get_bytes(input, 1)?).into_owned())
}

fn get_sound(input: &mut impl Read) -> io::Result<Vec<f32>> {
    let bytes = get_bytes(input, 4)?;
    let (samples, _) = bytes.as_chunks::<4>();
    Ok(samples.iter().map(|b| f32::from_le_bytes(*b)).collect())
}

impl Request {
    fn write(&self, out: &mut impl Write) -> io::Result<()> {
        match self {
            Self::Voice {
                id,
                sample_rate,
                samples,
                text,
            } => {
                put_number(out, 1)?;
                put_number(out, *id)?;
                put_number(out, *sample_rate)?;
                put_sound(out, samples)?;
                put_text(out, text)?;
            }
            Self::Speak { voice, text } => {
                put_number(out, 2)?;
                put_number(out, *voice)?;
                put_text(out, text)?;
            }
            Self::Cancel => put_number(out, 3)?,
        }
        out.flush()
    }

    fn read(input: &mut impl Read) -> io::Result<Self> {
        Ok(match get_number(input)? {
            1 => Self::Voice {
                id: get_number(input)?,
                sample_rate: get_number(input)?,
                samples: get_sound(input)?,
                text: get_text(input)?,
            },
            2 => Self::Speak {
                voice: get_number(input)?,
                text: get_text(input)?,
            },
            3 => Self::Cancel,
            _ => return Err(io::Error::other("unknown request")),
        })
    }
}

impl Reply {
    fn write(&self, out: &mut impl Write) -> io::Result<()> {
        match self {
            Self::Sound(samples) => {
                put_number(out, 1)?;
                put_sound(out, samples)?;
            }
            Self::Done(Ok(())) => put_number(out, 2)?,
            Self::Done(Err(message)) => {
                put_number(out, 3)?;
                put_text(out, message)?;
            }
        }
        out.flush()
    }

    fn read(input: &mut impl Read) -> io::Result<Self> {
        Ok(match get_number(input)? {
            1 => Self::Sound(get_sound(input)?),
            2 => Self::Done(Ok(())),
            3 => Self::Done(Err(get_text(input)?)),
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
                log::error!("the voice process stopped: {err:#}");
                1
            }
        };
        std::process::exit(code);
    }
}

fn host(root: &Path) -> Result<()> {
    // Whatever the library prints must not end up between the replies.
    let mut out = BufWriter::new(take_stdout()?);
    let cancelled = Arc::new(AtomicBool::new(false));
    let (sender, requests) = mpsc::channel();
    std::thread::spawn({
        let cancelled = cancelled.clone();
        move || {
            let mut input = BufReader::new(io::stdin());
            // Ends with the app, even in the middle of a sentence.
            while let Ok(request) = Request::read(&mut input) {
                if request == Request::Cancel {
                    cancelled.store(true, Ordering::Relaxed);
                } else if sender.send(request).is_err() {
                    break;
                }
            }
            std::process::exit(0);
        }
    });

    let mut qwen = match Qwen::load(root) {
        Ok(qwen) => {
            Reply::Done(Ok(())).write(&mut out)?;
            qwen
        }
        Err(err) => {
            Reply::Done(Err(format!("{err:#}"))).write(&mut out)?;
            return Ok(());
        }
    };
    let mut voices: Vec<(u32, VoiceParams)> = Vec::new();
    for request in requests {
        let result = match request {
            Request::Voice {
                id,
                sample_rate,
                samples,
                text,
            } => {
                let clip = ReferenceClip {
                    samples,
                    sample_rate,
                    text: Some(text),
                };
                let params = VoiceParams {
                    reference: Some(Arc::new(clip)),
                    ..VoiceParams::default()
                };
                let result = VoiceBackend::prepare(&mut qwen, &params);
                voices.push((id, params));
                result
            }
            Request::Speak { voice, text } => {
                cancelled.store(false, Ordering::Relaxed);
                match voices.iter().find(|(id, _)| *id == voice) {
                    Some((_, params)) => {
                        let mut failed = None;
                        let result = qwen.stream(&text, params, &mut |samples| {
                            if cancelled.load(Ordering::Relaxed) {
                                return false;
                            }
                            if samples.is_empty() {
                                return true;
                            }
                            let sent = Reply::Sound(samples.to_vec()).write(&mut out);
                            failed = sent.err();
                            failed.is_none()
                        });
                        if let Some(err) = failed {
                            return Err(err.into());
                        }
                        result
                    }
                    None => Err(anyhow!("unknown voice")),
                }
            }
            Request::Cancel => continue,
        };
        Reply::Done(result.map_err(|err| format!("{err:#}"))).write(&mut out)?;
    }
    Ok(())
}

/// The pipe to the app, after making prints go to the error output.
fn take_stdout() -> Result<std::fs::File> {
    use std::os::fd::FromRawFd as _;
    // SAFETY: duplicates and replaces descriptors this process owns.
    unsafe {
        let pipe = libc::dup(1);
        if pipe < 0 || libc::dup2(2, 1) < 0 {
            bail!("no output: {}", io::Error::last_os_error());
        }
        Ok(std::fs::File::from_raw_fd(pipe))
    }
}

/// Qwen3-TTS in its own process, which ends when this is dropped.
pub struct RemoteQwen {
    child: Child,
    requests: BufWriter<ChildStdin>,
    replies: mpsc::Receiver<Reply>,
    /// The voices the host knows; the position is the number.
    voices: Vec<Arc<ReferenceClip>>,
}

impl RemoteQwen {
    pub fn load(models_root: &Path) -> Result<Self> {
        let mut child = Command::new(transmogrify_plugins::host_program())
            .arg(ARGUMENT)
            .arg(models_root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .context("could not start the voice process")?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            let _ = child.kill();
            let _ = child.wait();
            bail!("the voice process has no pipes");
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
        let mut remote = Self {
            child,
            requests: BufWriter::new(stdin),
            replies,
            voices: Vec::new(),
        };
        remote.finish(LOAD_TIMEOUT)?;
        Ok(remote)
    }

    fn send(&mut self, request: &Request) -> Result<()> {
        request
            .write(&mut self.requests)
            .context("the voice process is gone")
    }

    /// Waits for the end of an answer and ignores the rest of it.
    fn finish(&mut self, patience: Duration) -> Result<()> {
        loop {
            match self.replies.recv_timeout(patience) {
                Ok(Reply::Sound(_)) => {}
                Ok(Reply::Done(result)) => return result.map_err(|err| anyhow!(err)),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    bail!("the voice process does not answer")
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => bail!("the voice process is gone"),
            }
        }
    }

    /// The number of a voice, after making sure that the host has it.
    fn voice(&mut self, params: &VoiceParams) -> Result<u32> {
        let clip = params
            .reference
            .as_ref()
            .ok_or_else(|| anyhow!("this voice needs a voice sample"))?;
        let known = self
            .voices
            .iter()
            .position(|known| Arc::ptr_eq(known, clip));
        if let Some(index) = known {
            return Ok(index as u32);
        }
        let id = self.voices.len() as u32;
        self.send(&Request::Voice {
            id,
            sample_rate: clip.sample_rate,
            samples: clip.samples.clone(),
            text: clip.text.clone().unwrap_or_default(),
        })?;
        // The host remembers the number even if it cannot use the voice.
        self.voices.push(clip.clone());
        self.finish(SPEAK_TIMEOUT)?;
        Ok(id)
    }
}

impl Drop for RemoteQwen {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl VoiceBackend for RemoteQwen {
    fn sample_rate(&self) -> u32 {
        crate::qwen::RATE
    }

    fn capabilities(&self) -> VoiceCaps {
        VoiceCaps {
            cloning: true,
            speakers: 0,
        }
    }

    fn prepare(&mut self, params: &VoiceParams) -> Result<()> {
        self.voice(params).map(|_| ())
    }

    fn synthesize(&mut self, text: &str, params: &VoiceParams) -> Result<Vec<f32>> {
        let mut all = Vec::new();
        self.stream(text, params, &mut |samples| {
            all.extend_from_slice(samples);
            true
        })?;
        Ok(all)
    }

    fn stream(
        &mut self,
        text: &str,
        params: &VoiceParams,
        sink: &mut dyn FnMut(&[f32]) -> bool,
    ) -> Result<()> {
        const TICK: Duration = Duration::from_millis(5);
        let voice = self.voice(params)?;
        self.send(&Request::Speak {
            voice,
            text: text.to_string(),
        })?;
        let mut last = std::time::Instant::now();
        loop {
            let samples = match self.replies.recv_timeout(TICK) {
                Ok(Reply::Sound(samples)) => {
                    last = std::time::Instant::now();
                    samples
                }
                Ok(Reply::Done(result)) => return result.map_err(|err| anyhow!(err)),
                Err(mpsc::RecvTimeoutError::Timeout) if last.elapsed() > SPEAK_TIMEOUT => {
                    bail!("the voice process does not answer")
                }
                Err(mpsc::RecvTimeoutError::Timeout) => Vec::new(),
                Err(mpsc::RecvTimeoutError::Disconnected) => bail!("the voice process is gone"),
            };
            if !sink(&samples) {
                self.send(&Request::Cancel)?;
                return self.finish(SPEAK_TIMEOUT);
            }
            // Time spent in `sink`, which waits while sound is playing, does
            // not count.
            if !samples.is_empty() {
                last = std::time::Instant::now();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_survive_the_pipe() {
        let requests = [
            Request::Voice {
                id: 7,
                sample_rate: 24_000,
                samples: vec![0.5, -1.0],
                text: "Héllo".into(),
            },
            Request::Cancel,
            Request::Speak {
                voice: 7,
                text: String::new(),
            },
        ];
        let mut pipe = Vec::new();
        for request in &requests {
            request.write(&mut pipe).unwrap();
        }
        let mut input = pipe.as_slice();
        for request in &requests {
            assert_eq!(&Request::read(&mut input).unwrap(), request);
        }
        assert!(Request::read(&mut input).is_err());

        let replies = [
            Reply::Sound(vec![0.25; 3]),
            Reply::Done(Ok(())),
            Reply::Done(Err("no".into())),
        ];
        let mut pipe = Vec::new();
        for reply in &replies {
            reply.write(&mut pipe).unwrap();
        }
        let mut input = pipe.as_slice();
        for reply in &replies {
            assert_eq!(&Reply::read(&mut input).unwrap(), reply);
        }
        // Nonsense does not make it reserve gigabytes.
        assert!(Reply::read(&mut [1, 0, 0, 0, 255, 255, 255, 255].as_slice()).is_err());
    }
}
