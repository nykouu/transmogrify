//! OSC control: lets other programs switch presets, mute, change the
//! source and speak text, and tells them what Transmogrify is doing.
//!
//! The addresses under `/transmogrify/` work with any OSC program. The
//! optional VRChat profile adds VRChat's own addresses (avatar parameters
//! in, chatbox out) and VRChat's default ports.
//!
//! | Incoming | Argument | Effect |
//! | --- | --- | --- |
//! | `/transmogrify/preset` | int (0 = none, 1 = default voice, then the presets) or name | Switch voice |
//! | `/transmogrify/mute` | bool, or none to toggle | Mute |
//! | `/transmogrify/source` | `"voice"` / `"real"`, bool, or none to toggle | Voice or real voice |
//! | `/transmogrify/say` | string | Speak the text |
//! | `/transmogrify/sound` | int (0 = stop all, 1 = first sound) or name | Play or stop a sound |
//! | `/transmogrify/music` | bool, or none to toggle | Play or pause the music |
//!
//! | Outgoing | Argument | When |
//! | --- | --- | --- |
//! | `/transmogrify/transcript` | string | A phrase was recognized or typed |
//! | `/transmogrify/speaking` | bool | The virtual microphone starts or stops carrying sound |
//! | `/transmogrify/preset` | string | The active voice changed |
//! | `/transmogrify/source` | string | Switched between voice and real voice |
//! | `/transmogrify/muted` | bool | Mute changed |

use std::net::{SocketAddr, ToSocketAddrs as _, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{anyhow, Context as _, Result};
use rosc::{OscMessage, OscPacket, OscType};
use serde::{Deserialize, Serialize};

/// VRChat receives on this port…
pub const VRCHAT_RECEIVE_PORT: u16 = 9000;
/// …and sends to this one.
pub const VRCHAT_SEND_PORT: u16 = 9001;
/// Avatar parameter (an Int) that selects a voice from VRChat.
pub const VRCHAT_PRESET_PARAMETER: &str = "TransmogrifyPreset";
/// VRChat's chatbox shows at most this many characters.
const CHATBOX_LIMIT: usize = 144;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OscSettings {
    pub enabled: bool,
    /// UDP port to listen on (ignored with the VRChat profile).
    pub listen_port: u16,
    /// Where to send state (ignored with the VRChat profile).
    pub send_host: String,
    pub send_port: u16,
    /// Use VRChat's ports and addresses.
    pub vrchat: bool,
    /// With the VRChat profile: show recognized and typed text in the
    /// chatbox.
    pub vrchat_chatbox: bool,
}

impl Default for OscSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            listen_port: 9010,
            send_host: "127.0.0.1".into(),
            send_port: 9011,
            vrchat: false,
            vrchat_chatbox: true,
        }
    }
}

impl OscSettings {
    fn listen_port(&self) -> u16 {
        if self.vrchat {
            VRCHAT_SEND_PORT
        } else {
            self.listen_port
        }
    }

    fn send_target(&self) -> (String, u16) {
        if self.vrchat {
            ("127.0.0.1".into(), VRCHAT_RECEIVE_PORT)
        } else {
            (self.send_host.clone(), self.send_port)
        }
    }
}

/// Something another program asked for.
#[derive(Debug, Clone, PartialEq)]
pub enum OscCommand {
    /// Switch to the n-th voice in the Presets tab: 0 is none, 1 the default
    /// voice, 2 the first preset.
    PresetIndex(usize),
    PresetName(String),
    /// `None` toggles.
    Mute(Option<bool>),
    /// `Some(true)` is the transformed voice, `Some(false)` the real one,
    /// `None` toggles.
    UseVoice(Option<bool>),
    Say(String),
    /// Speaks the n-th quick phrase (from 1).
    Phrase(usize),
    PhraseId(u32),
    /// Plays or stops the n-th sound (from 1); 0 stops all of them.
    Sound(usize),
    SoundName(String),
    SoundId(u32),
    /// `None` toggles.
    Music(Option<bool>),
    /// VRChat's own mute state changed.
    GameMuted(bool),
}

impl OscCommand {
    /// Reads a command as keys and the command line give it: a word, and
    /// after a slash its value, as in `mute`, `mute/on` or `preset/Gremlin`.
    pub fn from_text(text: &str) -> Option<Self> {
        let (word, value) = match text.split_once('/') {
            Some((word, value)) => (word, Some(value)),
            None => (text, None),
        };
        let switch = match value {
            None => Some(None),
            Some("on") => Some(Some(true)),
            Some("off") => Some(Some(false)),
            Some(_) => None,
        };
        // A number is a position; anything else a name.
        let number = value.and_then(|value| value.parse::<usize>().ok());
        let filled = value.filter(|value| !value.trim().is_empty());
        match word {
            "mute" => switch.map(Self::Mute),
            "voice" => switch.map(Self::UseVoice),
            "music" => switch.map(Self::Music),
            "stop-sounds" if value.is_none() => Some(Self::Sound(0)),
            "preset" => Some(match number {
                Some(index) => Self::PresetIndex(index),
                None => Self::PresetName(filled?.to_string()),
            }),
            "sound" => Some(match number {
                Some(index) => Self::Sound(index),
                None => Self::SoundName(filled?.to_string()),
            }),
            "sound-id" => value?.parse().ok().map(Self::SoundId),
            "say" => Some(Self::Say(filled?.to_string())),
            "phrase" => number.map(Self::Phrase),
            "phrase-id" => value?.parse().ok().map(Self::PhraseId),
            _ => None,
        }
    }
}

/// Something to tell other programs.
#[derive(Debug, Clone, PartialEq)]
pub enum OscStatus {
    Transcript(String),
    Speaking(bool),
    Preset(String),
    UsingVoice(bool),
    Muted(bool),
}

fn as_bool(arg: &OscType) -> Option<bool> {
    match arg {
        OscType::Bool(value) => Some(*value),
        OscType::Int(value) => Some(*value != 0),
        OscType::Float(value) => Some(*value != 0.0),
        _ => None,
    }
}

/// Turns an incoming message into a command, if it is one of ours.
pub fn parse(message: &OscMessage, vrchat: bool) -> Option<OscCommand> {
    let first = message.args.first();
    match message.addr.as_str() {
        "/transmogrify/preset" => match first? {
            OscType::Int(index) => Some(OscCommand::PresetIndex((*index).max(0) as usize)),
            OscType::Float(index) => Some(OscCommand::PresetIndex(index.max(0.0) as usize)),
            OscType::String(name) => Some(OscCommand::PresetName(name.clone())),
            _ => None,
        },
        "/transmogrify/mute" => Some(OscCommand::Mute(first.and_then(as_bool))),
        "/transmogrify/source" => Some(OscCommand::UseVoice(match first {
            Some(OscType::String(name)) => match name.as_str() {
                "voice" => Some(true),
                "real" | "passthrough" => Some(false),
                _ => return None,
            },
            Some(other) => Some(as_bool(other)?),
            None => None,
        })),
        "/transmogrify/say" => match first? {
            OscType::String(text) if !text.trim().is_empty() => Some(OscCommand::Say(text.clone())),
            _ => None,
        },
        "/transmogrify/phrase" => match first? {
            OscType::Int(number) => Some(OscCommand::Phrase(usize::try_from(*number).ok()?)),
            OscType::Float(number) => Some(OscCommand::Phrase(number.max(0.0) as usize)),
            _ => None,
        },
        "/transmogrify/sound" => match first? {
            OscType::Int(index) => Some(OscCommand::Sound((*index).max(0) as usize)),
            OscType::Float(index) => Some(OscCommand::Sound(index.max(0.0) as usize)),
            OscType::String(name) => Some(OscCommand::SoundName(name.clone())),
            _ => None,
        },
        "/transmogrify/music" => Some(OscCommand::Music(first.and_then(as_bool))),
        "/avatar/parameters/MuteSelf" if vrchat => Some(OscCommand::GameMuted(as_bool(first?)?)),
        address if vrchat => {
            let parameter = address.strip_prefix("/avatar/parameters/")?;
            if parameter != VRCHAT_PRESET_PARAMETER {
                return None;
            }
            match first? {
                OscType::Int(index) => Some(OscCommand::PresetIndex((*index).max(0) as usize)),
                _ => None,
            }
        }
        _ => None,
    }
}

/// The messages that report `status`.
pub fn encode(status: &OscStatus, settings: &OscSettings) -> Vec<OscMessage> {
    let message = |addr: &str, args: Vec<OscType>| OscMessage {
        addr: addr.to_string(),
        args,
    };
    let mut messages = Vec::new();
    match status {
        OscStatus::Transcript(text) => {
            messages.push(message(
                "/transmogrify/transcript",
                vec![OscType::String(text.clone())],
            ));
            if settings.vrchat && settings.vrchat_chatbox {
                let shown: String = text.chars().take(CHATBOX_LIMIT).collect();
                // Text, "send now" and "no notification sound".
                messages.push(message(
                    "/chatbox/input",
                    vec![
                        OscType::String(shown),
                        OscType::Bool(true),
                        OscType::Bool(false),
                    ],
                ));
            }
        }
        OscStatus::Speaking(on) => {
            messages.push(message("/transmogrify/speaking", vec![OscType::Bool(*on)]))
        }
        OscStatus::Preset(name) => messages.push(message(
            "/transmogrify/preset",
            vec![OscType::String(name.clone())],
        )),
        OscStatus::UsingVoice(voice) => {
            let source = if *voice { "voice" } else { "real" };
            messages.push(message(
                "/transmogrify/source",
                vec![OscType::String(source.into())],
            ));
        }
        OscStatus::Muted(muted) => {
            messages.push(message("/transmogrify/muted", vec![OscType::Bool(*muted)]))
        }
    }
    messages
}

/// A running OSC endpoint. Dropping it closes the socket.
pub struct OscServer {
    settings: OscSettings,
    socket: UdpSocket,
    target: SocketAddr,
    commands: mpsc::Receiver<OscCommand>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl OscServer {
    /// Starts listening. Fails if the port is taken (with the VRChat
    /// profile that usually means another OSC tool is running).
    pub fn start(settings: OscSettings) -> Result<Self> {
        let port = settings.listen_port();
        let socket = UdpSocket::bind(("127.0.0.1", port))
            .with_context(|| format!("OSC port {port} is in use by another program"))?;
        socket.set_read_timeout(Some(Duration::from_millis(200)))?;
        let (host, send_port) = settings.send_target();
        let target = (host.as_str(), send_port)
            .to_socket_addrs()
            .ok()
            .and_then(|mut addrs| addrs.next())
            .ok_or_else(|| anyhow!("cannot resolve the OSC target {host}:{send_port}"))?;

        let stop = Arc::new(AtomicBool::new(false));
        let (tx, commands) = mpsc::channel();
        let thread = {
            let socket = socket.try_clone()?;
            let stop = stop.clone();
            let vrchat = settings.vrchat;
            std::thread::Builder::new()
                .name("transmogrify-osc".into())
                .spawn(move || {
                    let mut buffer = [0u8; rosc::decoder::MTU];
                    while !stop.load(Ordering::Relaxed) {
                        let Ok((size, _)) = socket.recv_from(&mut buffer) else {
                            continue;
                        };
                        let Ok((_, packet)) = rosc::decoder::decode_udp(&buffer[..size]) else {
                            continue;
                        };
                        for message in flatten(packet) {
                            if let Some(command) = parse(&message, vrchat) {
                                if tx.send(command).is_err() {
                                    return;
                                }
                            }
                        }
                    }
                })
                .context("could not start the OSC thread")?
        };

        Ok(Self {
            settings,
            socket,
            target,
            commands,
            stop,
            thread: Some(thread),
        })
    }

    /// Next command from another program, if any.
    pub fn poll_command(&self) -> Option<OscCommand> {
        self.commands.try_recv().ok()
    }

    /// Reports a change. Errors are ignored: nobody may be listening.
    pub fn send(&self, status: &OscStatus) {
        for message in encode(status, &self.settings) {
            if let Ok(bytes) = rosc::encoder::encode(&OscPacket::Message(message)) {
                let _ = self.socket.send_to(&bytes, self.target);
            }
        }
    }
}

impl Drop for OscServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The messages in a packet (bundles can nest).
fn flatten(packet: OscPacket) -> Vec<OscMessage> {
    match packet {
        OscPacket::Message(message) => vec![message],
        OscPacket::Bundle(bundle) => bundle.content.into_iter().flat_map(flatten).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_commands_from_keys_and_the_command_line() {
        let read = OscCommand::from_text;
        assert_eq!(read("mute"), Some(OscCommand::Mute(None)));
        assert_eq!(read("mute/off"), Some(OscCommand::Mute(Some(false))));
        assert_eq!(read("mute/maybe"), None);
        assert_eq!(read("preset/2"), Some(OscCommand::PresetIndex(2)));
        assert_eq!(
            read("preset/AC/DC"),
            Some(OscCommand::PresetName("AC/DC".into()))
        );
        assert_eq!(read("preset"), None);
        assert_eq!(read("say/ "), None);
        assert_eq!(read("stop-sounds"), Some(OscCommand::Sound(0)));
        assert_eq!(read("sound-id/7"), Some(OscCommand::SoundId(7)));
        assert_eq!(read("phrase/1"), Some(OscCommand::Phrase(1)));
        assert_eq!(read("phrase/first"), None);
        assert_eq!(read(""), None);
    }

    fn msg(addr: &str, args: Vec<OscType>) -> OscMessage {
        OscMessage {
            addr: addr.into(),
            args,
        }
    }

    #[test]
    fn parses_generic_commands() {
        let p = |addr: &str, args| parse(&msg(addr, args), false);
        assert_eq!(
            p("/transmogrify/preset", vec![OscType::Int(2)]),
            Some(OscCommand::PresetIndex(2))
        );
        assert_eq!(
            p(
                "/transmogrify/preset",
                vec![OscType::String("Ember".into())]
            ),
            Some(OscCommand::PresetName("Ember".into()))
        );
        assert_eq!(
            p("/transmogrify/mute", vec![]),
            Some(OscCommand::Mute(None))
        );
        assert_eq!(
            p("/transmogrify/mute", vec![OscType::Bool(true)]),
            Some(OscCommand::Mute(Some(true)))
        );
        assert_eq!(
            p("/transmogrify/source", vec![OscType::String("real".into())]),
            Some(OscCommand::UseVoice(Some(false)))
        );
        assert_eq!(
            p("/transmogrify/source", vec![OscType::Int(1)]),
            Some(OscCommand::UseVoice(Some(true)))
        );
        assert_eq!(
            p("/transmogrify/say", vec![OscType::String("hello".into())]),
            Some(OscCommand::Say("hello".into()))
        );
        assert_eq!(
            p("/transmogrify/say", vec![OscType::String("  ".into())]),
            None
        );
        assert_eq!(
            p("/transmogrify/sound", vec![OscType::Int(2)]),
            Some(OscCommand::Sound(2))
        );
        assert_eq!(
            p("/transmogrify/music", vec![OscType::Bool(false)]),
            Some(OscCommand::Music(Some(false)))
        );
        assert_eq!(p("/something/else", vec![OscType::Int(1)]), None);
    }

    #[test]
    fn vrchat_addresses_need_the_profile() {
        let mute = msg("/avatar/parameters/MuteSelf", vec![OscType::Bool(true)]);
        assert_eq!(parse(&mute, false), None);
        assert_eq!(parse(&mute, true), Some(OscCommand::GameMuted(true)));
        let preset = msg(
            "/avatar/parameters/TransmogrifyPreset",
            vec![OscType::Int(3)],
        );
        assert_eq!(parse(&preset, true), Some(OscCommand::PresetIndex(3)));
        assert_eq!(
            parse(
                &msg("/avatar/parameters/Other", vec![OscType::Int(3)]),
                true
            ),
            None
        );
    }

    #[test]
    fn transcript_reaches_the_chatbox_only_with_the_profile() {
        let mut settings = OscSettings::default();
        let status = OscStatus::Transcript("hello there".into());
        assert_eq!(encode(&status, &settings).len(), 1);
        settings.vrchat = true;
        let messages = encode(&status, &settings);
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[1].addr, "/chatbox/input");
        settings.vrchat_chatbox = false;
        assert_eq!(encode(&status, &settings).len(), 1);
    }

    #[test]
    fn commands_arrive_over_udp() {
        let settings = OscSettings {
            enabled: true,
            listen_port: 39_417,
            send_port: 39_418,
            ..OscSettings::default()
        };
        let server = OscServer::start(settings).unwrap();
        let client = UdpSocket::bind("127.0.0.1:39418").unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();

        let packet =
            OscPacket::Message(msg("/transmogrify/say", vec![OscType::String("hi".into())]));
        client
            .send_to(&rosc::encoder::encode(&packet).unwrap(), "127.0.0.1:39417")
            .unwrap();
        let mut command = None;
        for _ in 0..100 {
            command = server.poll_command();
            if command.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(command, Some(OscCommand::Say("hi".into())));

        server.send(&OscStatus::Muted(true));
        let mut buffer = [0u8; 1024];
        let (size, _) = client.recv_from(&mut buffer).unwrap();
        let (_, packet) = rosc::decoder::decode_udp(&buffer[..size]).unwrap();
        assert_eq!(flatten(packet)[0].addr, "/transmogrify/muted");
    }
}
