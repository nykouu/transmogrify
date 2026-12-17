//! The plugin process.
//!
//! The main thread owns the plugin: settings, saved state and its window.
//! A second thread reads the pipe and processes audio as it arrives.

use std::io::{BufReader, BufWriter};
use std::os::fd::FromRawFd;
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use base64::Engine as _;

use crate::editor::Window;
use crate::formats::{self, Instance};
use crate::protocol::{self, Frame, FromHost, ToHost};

/// How often the main thread looks after the plugin and its window.
const TICK: Duration = Duration::from_millis(15);
/// Settings are reported this long after the last change.
const SETTLE: Duration = Duration::from_millis(600);

type Out = Arc<Mutex<BufWriter<std::fs::File>>>;

fn send(out: &Out, message: &FromHost) {
    if let Ok(mut out) = out.lock() {
        if protocol::write_message(&mut *out, message).is_err() {
            // The app is gone.
            std::process::exit(0);
        }
    }
}

pub fn run() -> ! {
    // Plugins print to standard output; keep that out of the protocol.
    // SAFETY: plain descriptor juggling before any other thread exists.
    let out = unsafe {
        let private = libc::dup(1);
        libc::dup2(2, 1);
        std::fs::File::from_raw_fd(private)
    };
    let out: Out = Arc::new(Mutex::new(BufWriter::new(out)));
    let instance: Arc<OnceLock<Arc<dyn Instance>>> = Arc::new(OnceLock::new());
    let changes: Arc<Mutex<Vec<(u32, f64)>>> = Arc::default();
    let (messages_tx, messages) = mpsc::channel();

    std::thread::spawn({
        let (out, instance, changes) = (out.clone(), instance.clone(), changes.clone());
        move || {
            let mut from = BufReader::new(std::io::stdin());
            loop {
                match protocol::read::<ToHost>(&mut from) {
                    Ok(Frame::Audio(mut samples)) => {
                        if let Some(instance) = instance.get() {
                            let changed = changes
                                .lock()
                                .map(|mut changes| std::mem::take(&mut *changes))
                                .unwrap_or_default();
                            instance.process(&mut samples, &changed);
                        }
                        if let Ok(mut out) = out.lock() {
                            if protocol::write_audio(&mut *out, &samples).is_err() {
                                std::process::exit(0);
                            }
                        }
                    }
                    Ok(Frame::Message(message)) => {
                        if messages_tx.send(message).is_err() {
                            break;
                        }
                    }
                    // The app closed the pipe. Plugins are not always able
                    // to shut down cleanly, so do not ask them to.
                    Err(_) => std::process::exit(0),
                }
            }
        }
    });

    let mut window: Option<Window> = None;
    let mut dirty_since: Option<Instant> = None;
    loop {
        match messages.recv_timeout(TICK) {
            Ok(ToHost::Load { plugin, state }) => {
                let loaded = formats::load(&plugin).and_then(|loaded| {
                    if let Some(state) = state {
                        let bytes = base64::engine::general_purpose::STANDARD.decode(state)?;
                        loaded.load(&bytes);
                    }
                    Ok(loaded)
                });
                match loaded {
                    Ok(loaded) => {
                        let info = loaded.info();
                        let _ = instance.set(loaded);
                        send(&out, &FromHost::Loaded(info));
                    }
                    Err(err) => {
                        send(&out, &FromHost::Failed(format!("{err:#}")));
                        std::process::exit(1);
                    }
                }
            }
            Ok(ToHost::SetParam { id, value }) => {
                if let Some(instance) = instance.get() {
                    instance.set_param(id, value);
                    if let Ok(mut changes) = changes.lock() {
                        changes.retain(|(other, _)| *other != id);
                        changes.push((id, value));
                    }
                    let text = instance.text(id, value);
                    send(&out, &FromHost::Changed(vec![(id, value, text)]));
                    dirty_since = Some(Instant::now());
                }
            }
            Ok(ToHost::OpenEditor) => {
                if let (Some(instance), None) = (instance.get(), &window) {
                    match open(&**instance) {
                        Ok(opened) => window = Some(opened),
                        Err(err) => eprintln!("could not open the plugin window: {err:#}"),
                    }
                }
            }
            Ok(ToHost::CloseEditor) => {
                if let (Some(instance), Some(_)) = (instance.get(), &window) {
                    instance.close_editor();
                    window = None;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => std::process::exit(0),
        }

        let Some(instance) = instance.get() else {
            continue;
        };
        let idle = instance.idle();
        if !idle.changed.is_empty() {
            let changed = idle
                .changed
                .into_iter()
                .map(|(id, value)| (id, value, instance.text(id, value)))
                .collect();
            send(&out, &FromHost::Changed(changed));
            dirty_since = Some(Instant::now());
        }
        if idle.dirty {
            dirty_since = Some(Instant::now());
        }
        if let Some(open) = &window {
            if let Some((width, height)) = idle.resize {
                let _ = open.resize(width, height);
            }
            if open.closed() || idle.closed {
                instance.close_editor();
                window = None;
                // Not every plugin reports every change, so save now.
                dirty_since = Some(Instant::now());
            }
        }
        // Changes reach the plugin with the next block; save after that.
        let waiting = changes.lock().is_ok_and(|changes| !changes.is_empty());
        if !waiting && dirty_since.is_some_and(|since| since.elapsed() > SETTLE) {
            dirty_since = None;
            if let Some(state) = instance.save() {
                let state = base64::engine::general_purpose::STANDARD.encode(state);
                send(&out, &FromHost::State(state));
            }
        }
    }
}

fn open(instance: &dyn Instance) -> anyhow::Result<Window> {
    let window = Window::open(&instance.info().name)?;
    let (width, height) = instance.open_editor(window.id())?;
    window.resize(width, height)?;
    window.show()?;
    Ok(window)
}
