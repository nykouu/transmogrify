//! The app's side of a plugin process.

use std::io::{BufReader, BufWriter};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context as _, Result};

use crate::protocol::{self, Frame, FromHost, ToHost};
use crate::{PluginInfo, PluginRef, HOST_ARGUMENT, MAX_BLOCK};

/// Windows plugins start Wine first, which can take a long time.
const LOAD_TIMEOUT: Duration = Duration::from_secs(90);
/// A plugin that takes longer than this for one block is given up on.
const BLOCK_TIMEOUT: Duration = Duration::from_millis(400);

/// Something a running plugin reports.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// Values that changed, with how the plugin writes them.
    Changed(Vec<(u32, f64, String)>),
    /// The plugin's settings, to be handed back on the next load.
    State(String),
}

/// A plugin running in its own process. Dropping it ends the process.
pub struct RemotePlugin {
    child: Child,
    input: Arc<Mutex<BufWriter<ChildStdin>>>,
    audio: mpsc::Receiver<Vec<f32>>,
    info: PluginInfo,
}

/// Sends settings to a [`RemotePlugin`] from another thread.
#[derive(Clone)]
pub struct Control {
    input: Arc<Mutex<BufWriter<ChildStdin>>>,
}

impl Control {
    fn send(&self, message: &ToHost) {
        if let Ok(mut input) = self.input.lock() {
            // A dead process is noticed by the audio side.
            let _ = protocol::write_message(&mut *input, message);
        }
    }

    pub fn set_param(&self, id: u32, value: f64) {
        self.send(&ToHost::SetParam { id, value });
    }

    pub fn open_editor(&self) {
        self.send(&ToHost::OpenEditor);
    }

    pub fn close_editor(&self) {
        self.send(&ToHost::CloseEditor);
    }
}

/// The program to start as a host. `/proc/self/exe` keeps working when the
/// file was replaced by an update in the meantime.
pub(crate) fn host_program() -> PathBuf {
    std::env::var_os("TRANSMOGRIFY_PLUGIN_HOST")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/proc/self/exe"))
}

impl RemotePlugin {
    /// Starts a process and loads `plugin` in it, waiting until it is ready.
    /// `events` is called from another thread.
    pub fn load(
        plugin: &PluginRef,
        state: Option<String>,
        mut events: impl FnMut(Event) + Send + 'static,
    ) -> Result<Self> {
        let mut child = Command::new(host_program())
            .arg(HOST_ARGUMENT)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .context("could not start the plugin process")?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            bail!("the plugin process has no pipes");
        };
        let (audio_tx, audio) = mpsc::channel();
        let (ready_tx, ready) = mpsc::channel::<Result<PluginInfo>>();
        std::thread::Builder::new()
            .name("transmogrify-plugin".into())
            .spawn(move || {
                let mut from = BufReader::new(stdout);
                while let Ok(frame) = protocol::read::<FromHost>(&mut from) {
                    match frame {
                        Frame::Audio(samples) => {
                            if audio_tx.send(samples).is_err() {
                                break;
                            }
                        }
                        Frame::Message(FromHost::Loaded(info)) => {
                            let _ = ready_tx.send(Ok(info));
                        }
                        Frame::Message(FromHost::Failed(message)) => {
                            let _ = ready_tx.send(Err(anyhow!(message)));
                        }
                        Frame::Message(FromHost::Changed(values)) => events(Event::Changed(values)),
                        Frame::Message(FromHost::State(state)) => events(Event::State(state)),
                    }
                }
            })?;

        let mut remote = Self {
            child,
            input: Arc::new(Mutex::new(BufWriter::new(stdin))),
            audio,
            info: PluginInfo {
                name: plugin.name.clone(),
                has_editor: false,
                params: Vec::new(),
            },
        };
        remote.control().send(&ToHost::Load {
            plugin: plugin.clone(),
            state,
        });
        remote.info = match ready.recv_timeout(LOAD_TIMEOUT) {
            Ok(info) => info?,
            Err(mpsc::RecvTimeoutError::Timeout) => bail!("the plugin took too long to load"),
            Err(mpsc::RecvTimeoutError::Disconnected) => bail!("the plugin crashed while loading"),
        };
        Ok(remote)
    }

    pub fn info(&self) -> &PluginInfo {
        &self.info
    }

    pub fn control(&self) -> Control {
        Control {
            input: self.input.clone(),
        }
    }

    /// Processes mono audio in place. An error means the plugin crashed or
    /// hung and is of no more use; the audio is then unchanged from the
    /// block that failed on.
    pub fn process(&mut self, samples: &mut [f32]) -> Result<()> {
        for block in samples.chunks_mut(MAX_BLOCK) {
            let sent = Instant::now();
            self.input
                .lock()
                .map_err(|_| anyhow!("the plugin connection is broken"))
                .and_then(|mut input| Ok(protocol::write_audio(&mut *input, block)?))
                .context("the plugin crashed")?;
            let left = BLOCK_TIMEOUT.saturating_sub(sent.elapsed());
            match self.audio.recv_timeout(left) {
                Ok(done) if done.len() == block.len() => {
                    for (sample, value) in block.iter_mut().zip(done) {
                        // Broken plugins can produce NaN, which would spread.
                        *sample = if value.is_finite() {
                            value.clamp(-4.0, 4.0)
                        } else {
                            0.0
                        };
                    }
                }
                Ok(_) => bail!("the plugin returned the wrong amount of audio"),
                Err(mpsc::RecvTimeoutError::Timeout) => bail!("the plugin stopped responding"),
                Err(mpsc::RecvTimeoutError::Disconnected) => bail!("the plugin crashed"),
            }
        }
        Ok(())
    }
}

impl Drop for RemotePlugin {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
