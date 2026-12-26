//! Online voices: text-to-speech services reached over the internet.
//!
//! What is said or typed is sent to the service, which may charge for it.
//! Their keys are kept in the system keyring (see [`secrets`]).
//!
//! - **TikTok**, through a public relay (TikTok has no API of its own).
//! - **Microsoft Azure** AI Speech.
//! - **Amazon Polly**.
//! - **Google Cloud** Text-to-Speech, with an API key.
//! - **ElevenLabs**, streamed as it is made.
//! - **Uberduck**.

pub mod secrets;
pub mod sigv4;

use std::collections::BTreeMap;
use std::io::Read as _;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Context as _, Result};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::tts::{VoiceBackend, VoiceCaps, VoiceParams};

/// Every voice is given to the pipeline at this rate.
pub const RATE: u32 = 24_000;

/// The services.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    TikTok,
    Azure,
    Polly,
    Google,
    ElevenLabs,
    Uberduck,
}

/// What a service needs to be reached, by [`Field::key`].
pub type Credentials = BTreeMap<String, String>;

/// One thing to fill in for a service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Field {
    pub key: &'static str,
    /// Shown as dots.
    pub secret: bool,
    /// Can be left empty.
    pub optional: bool,
}

const fn field(key: &'static str, secret: bool, optional: bool) -> Field {
    Field {
        key,
        secret,
        optional,
    }
}

/// Fields every service has: another address for it, for testing or a
/// relay of one's own.
pub const ENDPOINT: &str = "endpoint";
pub const KEY: &str = "key";
pub const REGION: &str = "region";
pub const ACCESS_KEY: &str = "access_key";
pub const SECRET_KEY: &str = "secret_key";

impl Provider {
    pub const ALL: [Provider; 6] = [
        Provider::TikTok,
        Provider::Azure,
        Provider::Polly,
        Provider::Google,
        Provider::ElevenLabs,
        Provider::Uberduck,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Provider::TikTok => "tiktok",
            Provider::Azure => "azure",
            Provider::Polly => "polly",
            Provider::Google => "google",
            Provider::ElevenLabs => "elevenlabs",
            Provider::Uberduck => "uberduck",
        }
    }

    /// Its name, which is not translated.
    pub fn name(self) -> &'static str {
        match self {
            Provider::TikTok => "TikTok",
            Provider::Azure => "Microsoft Azure",
            Provider::Polly => "Amazon Polly",
            Provider::Google => "Google Cloud",
            Provider::ElevenLabs => "ElevenLabs",
            Provider::Uberduck => "Uberduck",
        }
    }

    /// What has to be filled in, in order.
    pub fn fields(self) -> &'static [Field] {
        // The relay's address; it has a default.
        const TIKTOK: [Field; 1] = [field(ENDPOINT, false, true)];
        const AZURE: [Field; 2] = [field(KEY, true, false), field(REGION, false, false)];
        const POLLY: [Field; 3] = [
            field(ACCESS_KEY, false, false),
            field(SECRET_KEY, true, false),
            field(REGION, false, false),
        ];
        const ONE_KEY: [Field; 1] = [field(KEY, true, false)];
        match self {
            Provider::TikTok => &TIKTOK,
            Provider::Azure => &AZURE,
            Provider::Polly => &POLLY,
            Provider::Google | Provider::ElevenLabs | Provider::Uberduck => &ONE_KEY,
        }
    }

    /// Where its account and keys are managed.
    pub fn keys_page(self) -> &'static str {
        match self {
            Provider::TikTok => "https://github.com/Weilbyte/tiktok-tts",
            Provider::Azure => {
                "https://portal.azure.com/#create/Microsoft.CognitiveServicesSpeechServices"
            }
            Provider::Polly => "https://console.aws.amazon.com/iam/home#/security_credentials",
            Provider::Google => "https://console.cloud.google.com/apis/credentials",
            Provider::ElevenLabs => "https://elevenlabs.io/app/settings/api-keys",
            Provider::Uberduck => "https://app.uberduck.ai/api",
        }
    }

    /// The models or engines to choose between, best for a live voice
    /// first, with names that are not translated. Empty if there is no
    /// choice, or it depends on the voice (Polly).
    pub fn models(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Provider::ElevenLabs => &[
                ("eleven_flash_v2_5", "Flash v2.5"),
                ("eleven_turbo_v2_5", "Turbo v2.5"),
                ("eleven_multilingual_v2", "Multilingual v2"),
            ],
            _ => &[],
        }
    }

    fn default_endpoint(self, credentials: &Credentials) -> String {
        let region = credentials.get(REGION).map_or("", |r| r.trim());
        match self {
            Provider::TikTok => "https://tiktok-tts.weilbyte.dev".into(),
            Provider::Azure => format!("https://{region}.tts.speech.microsoft.com"),
            Provider::Polly => format!("https://polly.{region}.amazonaws.com"),
            Provider::Google => "https://texttospeech.googleapis.com".into(),
            Provider::ElevenLabs => "https://api.elevenlabs.io".into(),
            Provider::Uberduck => "https://api.uberduck.ai".into(),
        }
    }
}

/// An online voice, as a preset keeps it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CloudVoice {
    pub provider: Provider,
    /// The service's name for the voice.
    pub voice: String,
    /// Its language code, where the service wants it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub language: String,
    /// Polly's engine, ElevenLabs' or Uberduck's model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// A voice a service offers.
#[derive(Debug, Clone, PartialEq)]
pub struct VoiceInfo {
    pub id: String,
    pub name: String,
    /// A language code or name, as the service gives it.
    pub language: String,
    pub gender: String,
    /// Engines or models it works with (Polly, Uberduck).
    pub models: Vec<String>,
}

impl VoiceInfo {
    /// The voice to keep, with the best model it has.
    pub fn voice(&self, provider: Provider) -> CloudVoice {
        let model = match provider {
            Provider::Polly => ["generative", "neural", "long-form", "standard"]
                .into_iter()
                .find(|engine| self.models.iter().any(|m| m == engine))
                .map(str::to_string),
            Provider::ElevenLabs => provider.models().first().map(|(id, _)| id.to_string()),
            Provider::Uberduck => self.models.first().cloned(),
            _ => None,
        };
        // Only these need it to speak.
        let language = match provider {
            Provider::Azure | Provider::Google => self.language.clone(),
            _ => String::new(),
        };
        CloudVoice {
            provider,
            voice: self.id.clone(),
            language,
            model,
        }
    }
}

fn get<'a>(credentials: &'a Credentials, key: &str) -> Result<&'a str> {
    credentials
        .get(key)
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| anyhow!("the {key} is missing"))
}

fn endpoint(provider: Provider, credentials: &Credentials) -> String {
    credentials
        .get(ENDPOINT)
        .map(|value| value.trim().trim_end_matches('/'))
        .filter(|value| !value.is_empty())
        .map_or_else(|| provider.default_endpoint(credentials), str::to_string)
}

pub(crate) fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout(Duration::from_secs(60))
        .user_agent(concat!("Transmogrify/", env!("CARGO_PKG_VERSION")))
        .build()
}

/// What went wrong, as plainly as the service says it.
pub(crate) fn failure(err: ureq::Error) -> anyhow::Error {
    match err {
        ureq::Error::Status(status, response) => {
            let mut body = String::new();
            let _ = response
                .into_reader()
                .take(16_384)
                .read_to_string(&mut body);
            let said = serde_json::from_str::<Value>(&body)
                .ok()
                .and_then(|value| {
                    [
                        "/error/message",
                        "/detail/message",
                        "/message",
                        "/Message",
                        "/error",
                        "/detail",
                    ]
                    .iter()
                    .find_map(|at| {
                        value
                            .pointer(at)
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    })
                })
                .unwrap_or_else(|| body.trim().chars().take(200).collect());
            let what = match status {
                401 | 403 => "the key was refused",
                404 => "the voice or address was not found",
                429 => "too many requests, or the quota is used up",
                400 | 422 => "the request was refused",
                _ => "the service failed",
            };
            if said.is_empty() {
                anyhow!("{what} (HTTP {status})")
            } else {
                anyhow!("{what} (HTTP {status}): {said}")
            }
        }
        ureq::Error::Transport(transport) => {
            log::debug!("{transport}");
            anyhow!("the service cannot be reached ({})", transport.kind())
        }
    }
}

trait SendJson {
    fn send_json_value(self, value: Value) -> Result<ureq::Response>;
}

impl SendJson for ureq::Request {
    fn send_json_value(self, value: Value) -> Result<ureq::Response> {
        self.set("Content-Type", "application/json")
            .send_bytes(&serde_json::to_vec(&value)?)
            .map_err(failure)
    }
}

fn read_all(response: ureq::Response, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    response
        .into_reader()
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .context("the answer was cut off")?;
    if bytes.len() as u64 > limit {
        bail!("the answer is too large");
    }
    Ok(bytes)
}

const MAX_AUDIO: u64 = 64 * 1024 * 1024;
const MAX_LIST: u64 = 32 * 1024 * 1024;

pub(crate) fn json_of(response: ureq::Response) -> Result<Value> {
    serde_json::from_slice(&read_all(response, MAX_LIST)?).context("the answer is not JSON")
}

fn text_of<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

// ── Audio ──────────────────────────────────────────────────────────────────

/// Signed 16-bit little-endian samples.
fn pcm16(bytes: &[u8]) -> Vec<f32> {
    let (pairs, _) = bytes.as_chunks::<2>();
    pairs
        .iter()
        .map(|pair| f32::from(i16::from_le_bytes(*pair)) / 32_768.0)
        .collect()
}

/// A WAV or MP3 file, as mono samples and their rate.
fn decode(bytes: Vec<u8>) -> Result<(Vec<f32>, u32)> {
    if bytes.starts_with(b"RIFF") {
        let audio = crate::wav::parse(&bytes)?;
        return Ok((audio.samples, audio.sample_rate));
    }
    use symphonia::core::audio::SampleBuffer;
    use symphonia::core::codecs::{DecoderOptions, CODEC_TYPE_NULL};
    use symphonia::core::errors::Error;
    use symphonia::core::io::MediaSourceStream;
    let source = MediaSourceStream::new(Box::new(std::io::Cursor::new(bytes)), Default::default());
    let mut format = symphonia::default::get_probe()
        .format(
            &Default::default(),
            source,
            &Default::default(),
            &Default::default(),
        )
        .context("the service sent sound that cannot be read")?
        .format;
    let track = format
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
        .ok_or_else(|| anyhow!("the service sent no sound"))?;
    let (id, mut rate) = (track.id, track.codec_params.sample_rate.unwrap_or(RATE));
    let mut decoder =
        symphonia::default::get_codecs().make(&track.codec_params, &DecoderOptions::default())?;
    let mut samples = Vec::new();
    loop {
        let packet = match format.next_packet() {
            Ok(packet) => packet,
            Err(Error::IoError(_)) | Err(Error::ResetRequired) => break,
            Err(err) => return Err(err.into()),
        };
        if packet.track_id() != id {
            continue;
        }
        let decoded = match decoder.decode(&packet) {
            Ok(decoded) => decoded,
            Err(Error::DecodeError(_)) => continue,
            Err(err) => return Err(err.into()),
        };
        let spec = *decoded.spec();
        rate = spec.rate;
        let channels = spec.channels.count().max(1);
        let mut buffer = SampleBuffer::<f32>::new(decoded.capacity() as u64, spec);
        buffer.copy_interleaved_ref(decoded);
        samples.extend(
            buffer
                .samples()
                .chunks(channels)
                .map(|frame| frame.iter().sum::<f32>() / channels as f32),
        );
    }
    Ok((samples, rate))
}

fn at_rate((samples, rate): (Vec<f32>, u32)) -> Vec<f32> {
    crate::utau::bank::resample(&samples, rate, RATE)
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

// ── Voices ─────────────────────────────────────────────────────────────────

/// The voices a service offers to this account.
pub fn voices(provider: Provider, credentials: &Credentials) -> Result<Vec<VoiceInfo>> {
    let base = endpoint(provider, credentials);
    let agent = agent();
    let mut voices = match provider {
        Provider::TikTok => {
            // The list is fixed, but whether the relay answers is not.
            agent
                .get(&format!("{base}/api/status"))
                .call()
                .map_err(failure)?;
            tiktok_voices()
        }
        Provider::Azure => {
            let list = agent
                .get(&format!("{base}/cognitiveservices/voices/list"))
                .set("Ocp-Apim-Subscription-Key", get(credentials, KEY)?)
                .call()
                .map_err(failure)?;
            let list = json_of(list)?;
            list.as_array()
                .context("the voice list is not a list")?
                .iter()
                .map(|voice| VoiceInfo {
                    id: text_of(voice, "ShortName").into(),
                    name: [text_of(voice, "DisplayName"), text_of(voice, "LocalName")]
                        .into_iter()
                        .find(|name| !name.is_empty())
                        .unwrap_or_default()
                        .into(),
                    language: text_of(voice, "Locale").into(),
                    gender: text_of(voice, "Gender").into(),
                    models: Vec::new(),
                })
                .collect()
        }
        Provider::Polly => {
            let mut voices = Vec::new();
            let mut next: Option<String> = None;
            loop {
                let query: Vec<(&str, &str)> = next
                    .as_deref()
                    .map(|token| vec![("NextToken", token)])
                    .unwrap_or_default();
                let list = json_of(polly(
                    &agent,
                    credentials,
                    "GET",
                    "/v1/voices",
                    &query,
                    b"",
                )?)?;
                for voice in list["Voices"].as_array().into_iter().flatten() {
                    voices.push(VoiceInfo {
                        id: text_of(voice, "Id").into(),
                        name: text_of(voice, "Name").into(),
                        language: text_of(voice, "LanguageCode").into(),
                        gender: text_of(voice, "Gender").into(),
                        models: voice["SupportedEngines"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect(),
                    });
                }
                next = list["NextToken"].as_str().map(str::to_string);
                if next.is_none() || voices.len() > 10_000 {
                    break voices;
                }
            }
        }
        Provider::Google => {
            let list = agent
                .get(&format!("{base}/v1/voices"))
                .query("key", get(credentials, KEY)?)
                .call()
                .map_err(failure)?;
            let list = json_of(list)?;
            list["voices"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|voice| {
                    let name = text_of(voice, "name");
                    VoiceInfo {
                        id: name.into(),
                        name: name.into(),
                        language: voice["languageCodes"][0]
                            .as_str()
                            .unwrap_or_default()
                            .into(),
                        gender: text_of(voice, "ssmlGender").to_lowercase(),
                        models: Vec::new(),
                    }
                })
                .collect()
        }
        Provider::ElevenLabs => {
            let list = agent
                .get(&format!("{base}/v1/voices"))
                .set("xi-api-key", get(credentials, KEY)?)
                .call()
                .map_err(failure)?;
            let list = json_of(list)?;
            list["voices"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|voice| {
                    let labels = &voice["labels"];
                    VoiceInfo {
                        id: text_of(voice, "voice_id").into(),
                        name: text_of(voice, "name").into(),
                        language: [text_of(labels, "language"), text_of(labels, "accent")]
                            .into_iter()
                            .find(|l| !l.is_empty())
                            .unwrap_or_default()
                            .into(),
                        gender: text_of(labels, "gender").into(),
                        models: Vec::new(),
                    }
                })
                .collect()
        }
        Provider::Uberduck => {
            let key = get(credentials, KEY)?;
            let mut voices = Vec::new();
            loop {
                let list = agent
                    .get(&format!("{base}/v1/voices"))
                    .set("Authorization", &format!("Bearer {key}"))
                    .query("limit", "1000")
                    .query("offset", &voices.len().to_string())
                    .call()
                    .map_err(failure)?;
                let list = json_of(list)?;
                let page = list["voices"].as_array().cloned().unwrap_or_default();
                for voice in &page {
                    voices.push(VoiceInfo {
                        id: text_of(voice, "name").into(),
                        name: [text_of(voice, "display_name"), text_of(voice, "name")]
                            .into_iter()
                            .find(|name| !name.is_empty())
                            .unwrap_or_default()
                            .into(),
                        language: text_of(voice, "language").into(),
                        gender: text_of(voice, "gender").into(),
                        models: Vec::new(),
                    });
                }
                let total = list["total"].as_u64().unwrap_or(0) as usize;
                if page.is_empty() || voices.len() >= total || voices.len() > 20_000 {
                    break voices;
                }
            }
        }
    };
    voices.retain(|voice| !voice.id.is_empty());
    if voices.is_empty() {
        bail!("the service offers no voices to this account");
    }
    if provider != Provider::TikTok {
        voices.sort_by(|a, b| (&a.language, &a.name).cmp(&(&b.language, &b.name)));
    }
    Ok(voices)
}

/// The relay's voices, as its page lists them.
fn tiktok_voices() -> Vec<VoiceInfo> {
    const GROUPS: &[(&str, &[(&str, &str)])] = &[
        (
            "English US",
            &[
                ("en_us_001", "Female"),
                ("en_us_006", "Male 1"),
                ("en_us_007", "Male 2"),
                ("en_us_009", "Male 3"),
                ("en_us_010", "Male 4"),
            ],
        ),
        (
            "English UK",
            &[("en_uk_001", "Male 1"), ("en_uk_003", "Male 2")],
        ),
        (
            "English AU",
            &[("en_au_001", "Female"), ("en_au_002", "Male")],
        ),
        ("French", &[("fr_001", "Male 1"), ("fr_002", "Male 2")]),
        ("German", &[("de_001", "Female"), ("de_002", "Male")]),
        ("Spanish", &[("es_002", "Male")]),
        (
            "Spanish MX",
            &[
                ("es_mx_002", "Male 1"),
                ("es_male_m3", "Male 2"),
                ("es_female_f6", "Female 1"),
                ("es_female_fp1", "Female 2"),
                ("es_mx_female_supermom", "Female 3"),
            ],
        ),
        (
            "Portuguese BR",
            &[
                ("br_003", "Female 2"),
                ("br_004", "Female 3"),
                ("br_005", "Male"),
            ],
        ),
        ("Indonesian", &[("id_001", "Female")]),
        (
            "Japanese",
            &[
                ("jp_001", "Female 1"),
                ("jp_003", "Female 2"),
                ("jp_005", "Female 3"),
                ("jp_006", "Male"),
            ],
        ),
        (
            "Korean",
            &[
                ("kr_002", "Male 1"),
                ("kr_004", "Male 2"),
                ("kr_003", "Female"),
            ],
        ),
        (
            "Characters",
            &[
                ("en_us_ghostface", "Ghostface"),
                ("en_us_chewbacca", "Chewbacca"),
                ("en_us_c3po", "C3PO"),
                ("en_us_stitch", "Stitch"),
                ("en_us_stormtrooper", "Stormtrooper"),
                ("en_us_rocket", "Rocket"),
            ],
        ),
        (
            "Singing",
            &[
                ("en_female_f08_salut_damour", "Alto"),
                ("en_male_m03_lobby", "Tenor"),
                ("en_male_m03_sunshine_soon", "Sunshine Soon"),
                ("en_female_f08_warmy_breeze", "Warmy Breeze"),
                ("en_female_ht_f08_glorious", "Glorious"),
                ("en_male_sing_funny_it_goes_up", "It Goes Up"),
                ("en_male_m2_xhxs_m03_silly", "Chipmunk"),
                ("en_female_ht_f08_wonderful_world", "Dramatic"),
            ],
        ),
    ];
    GROUPS
        .iter()
        .flat_map(|(group, voices)| {
            voices.iter().map(|(id, name)| VoiceInfo {
                id: id.to_string(),
                name: name.to_string(),
                language: group.to_string(),
                gender: String::new(),
                models: Vec::new(),
            })
        })
        .collect()
}

// ── Speaking ───────────────────────────────────────────────────────────────

/// A signed request to Amazon Polly.
fn polly(
    agent: &ureq::Agent,
    credentials: &Credentials,
    method: &str,
    path: &str,
    query: &[(&str, &str)],
    body: &[u8],
) -> Result<ureq::Response> {
    let base = endpoint(Provider::Polly, credentials);
    let host = base
        .split_once("://")
        .map_or(base.as_str(), |(_, rest)| rest)
        .split('/')
        .next()
        .unwrap_or_default()
        .to_string();
    let time = sigv4::now();
    let content_type = "application/json";
    let headers: &[(&str, &str)] = if body.is_empty() {
        &[]
    } else {
        &[("content-type", content_type)]
    };
    let authorization = sigv4::authorization(
        &sigv4::Request {
            method,
            host: &host,
            path,
            query,
            headers,
            body,
        },
        &sigv4::Key {
            access: get(credentials, ACCESS_KEY)?,
            secret: get(credentials, SECRET_KEY)?,
            region: get(credentials, REGION)?,
            service: "polly",
        },
        &time,
    );
    let mut request = agent
        .request(method, &format!("{base}{path}"))
        .set("X-Amz-Date", &time)
        .set("Authorization", &authorization);
    for (name, value) in query {
        request = request.query(name, value);
    }
    if body.is_empty() {
        request.call()
    } else {
        request.set("Content-Type", content_type).send_bytes(body)
    }
    .map_err(failure)
}

/// Says `text` with `voice` at `speed`, handing the sound (at [`RATE`]) to
/// `sink` as it comes; it stops early once `sink` returns false.
pub fn speak(
    voice: &CloudVoice,
    credentials: &Credentials,
    text: &str,
    speed: f32,
    sink: &mut dyn FnMut(&[f32]) -> bool,
) -> Result<()> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(());
    }
    let base = endpoint(voice.provider, credentials);
    let agent = agent();
    let speed = speed.clamp(0.5, 2.0);
    let samples = match voice.provider {
        Provider::TikTok => {
            let response = agent
                .post(&format!("{base}/api/generate"))
                .send_json_value(json!({ "text": text, "voice": voice.voice }))?;
            at_rate(decode(read_all(response, MAX_AUDIO)?)?)
        }
        Provider::Azure => {
            let language = if voice.language.is_empty() {
                voice
                    .voice
                    .splitn(3, '-')
                    .take(2)
                    .collect::<Vec<_>>()
                    .join("-")
            } else {
                voice.language.clone()
            };
            let ssml = format!(
                "<speak version='1.0' xml:lang='{}' xmlns='http://www.w3.org/2001/10/synthesis'>\
                 <voice name='{}'><prosody rate='{:+.0}%'>{}</prosody></voice></speak>",
                escape(&language),
                escape(&voice.voice),
                (speed - 1.0) * 100.0,
                escape(text)
            );
            let response = agent
                .post(&format!("{base}/cognitiveservices/v1"))
                .set("Ocp-Apim-Subscription-Key", get(credentials, KEY)?)
                .set("Content-Type", "application/ssml+xml")
                .set("X-Microsoft-OutputFormat", "raw-24khz-16bit-mono-pcm")
                .send_string(&ssml)
                .map_err(failure)?;
            return stream_pcm(response, sink);
        }
        Provider::Polly => {
            let (text_type, said) = if (speed - 1.0).abs() < 0.01 {
                ("text", text.to_string())
            } else {
                let rate = (speed * 100.0).round();
                (
                    "ssml",
                    format!(
                        "<speak><prosody rate=\"{rate}%\">{}</prosody></speak>",
                        escape(text)
                    ),
                )
            };
            let mut body = json!({
                "OutputFormat": "pcm",
                "SampleRate": "16000",
                "Text": said,
                "TextType": text_type,
                "VoiceId": voice.voice,
            });
            if let Some(engine) = &voice.model {
                body["Engine"] = json!(engine);
            }
            let body = serde_json::to_vec(&body)?;
            let response = polly(&agent, credentials, "POST", "/v1/speech", &[], &body)?;
            let samples = pcm16(&read_all(response, MAX_AUDIO)?);
            crate::utau::bank::resample(&samples, 16_000, RATE)
        }
        Provider::Google => {
            let mut chosen = json!({ "name": voice.voice });
            let language = if voice.language.is_empty() {
                voice
                    .voice
                    .splitn(3, '-')
                    .take(2)
                    .collect::<Vec<_>>()
                    .join("-")
            } else {
                voice.language.clone()
            };
            chosen["languageCode"] = json!(language);
            let response = agent
                .post(&format!("{base}/v1/text:synthesize"))
                .query("key", get(credentials, KEY)?)
                .send_json_value(json!({
                    "input": { "text": text },
                    "voice": chosen,
                    "audioConfig": {
                        "audioEncoding": "LINEAR16",
                        "sampleRateHertz": RATE,
                        "speakingRate": speed,
                    },
                }))?;
            let answer = json_of(response)?;
            let audio = base64::engine::general_purpose::STANDARD
                .decode(text_of(&answer, "audioContent"))
                .context("the service sent damaged sound")?;
            if audio.starts_with(b"RIFF") {
                at_rate(decode(audio)?)
            } else {
                pcm16(&audio)
            }
        }
        Provider::ElevenLabs => {
            let model = voice
                .model
                .clone()
                .unwrap_or_else(|| Provider::ElevenLabs.models()[0].0.to_string());
            let response = agent
                .post(&format!(
                    "{base}/v1/text-to-speech/{}/stream",
                    sigv4::encode(&voice.voice)
                ))
                .query("output_format", "pcm_24000")
                .set("xi-api-key", get(credentials, KEY)?)
                .send_json_value(json!({
                    "text": text,
                    "model_id": model,
                    "voice_settings": { "speed": speed.clamp(0.7, 1.2) },
                }))?;
            return stream_pcm(response, sink);
        }
        Provider::Uberduck => {
            let key = get(credentials, KEY)?;
            let mut body = json!({
                "text": text,
                "voice": voice.voice,
                "output_format": "wav",
                "extended": { "speed": speed },
            });
            if let Some(model) = &voice.model {
                body["model"] = json!(model);
            }
            let response = agent
                .post(&format!("{base}/v1/text-to-speech"))
                .set("Authorization", &format!("Bearer {key}"))
                .send_json_value(body)?;
            let answer = json_of(response)?;
            let url = text_of(&answer, "audio_url");
            if !url.starts_with("https://") && !url.starts_with("http://") {
                bail!("the service sent no sound");
            }
            let audio = agent.get(url).call().map_err(failure)?;
            at_rate(decode(read_all(audio, MAX_AUDIO)?)?)
        }
    };
    sink(&samples);
    Ok(())
}

/// Hands on 16-bit sound at [`RATE`] as it arrives.
fn stream_pcm(response: ureq::Response, sink: &mut dyn FnMut(&[f32]) -> bool) -> Result<()> {
    let mut reader = response.into_reader().take(MAX_AUDIO);
    let mut buffer = vec![0u8; 4800];
    let mut odd: Option<u8> = None;
    loop {
        let count = reader.read(&mut buffer).context("the sound was cut off")?;
        if count == 0 {
            return Ok(());
        }
        let mut bytes = Vec::with_capacity(count + 1);
        bytes.extend(odd.take());
        bytes.extend_from_slice(&buffer[..count]);
        if bytes.len() % 2 == 1 {
            odd = bytes.pop();
        }
        if !sink(&pcm16(&bytes)) {
            return Ok(());
        }
    }
}

// ── The backend ────────────────────────────────────────────────────────────

/// Speaks with whichever online voice the parameters name. The keys are read
/// from the keyring the first time each service is used.
#[derive(Default)]
pub struct CloudBackend {
    keys: BTreeMap<Provider, Credentials>,
}

impl CloudBackend {
    fn credentials(&mut self, provider: Provider) -> Result<&Credentials> {
        if let std::collections::btree_map::Entry::Vacant(entry) = self.keys.entry(provider) {
            let credentials = secrets::load(provider)?.unwrap_or_default();
            let missing = provider.fields().iter().any(|field| {
                !field.optional
                    && credentials
                        .get(field.key)
                        .is_none_or(|v| v.trim().is_empty())
            });
            if missing {
                bail!("there is no key for {} yet", provider.name());
            }
            entry.insert(credentials);
        }
        Ok(&self.keys[&provider])
    }

    fn voice(params: &VoiceParams) -> Result<Arc<CloudVoice>> {
        params
            .cloud
            .clone()
            .ok_or_else(|| anyhow!("no online voice was chosen"))
    }
}

impl VoiceBackend for CloudBackend {
    fn sample_rate(&self) -> u32 {
        RATE
    }

    fn capabilities(&self) -> VoiceCaps {
        VoiceCaps {
            cloning: false,
            speakers: 0,
        }
    }

    fn prepare(&mut self, params: &VoiceParams) -> Result<()> {
        let voice = Self::voice(params)?;
        // The key may have been changed since.
        self.keys.remove(&voice.provider);
        self.credentials(voice.provider).map(|_| ())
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
        let voice = Self::voice(params)?;
        let credentials = self.credentials(voice.provider)?.clone();
        let result = speak(&voice, &credentials, text, params.speed, sink);
        if result.is_err() {
            // The key may have been changed since.
            self.keys.remove(&voice.provider);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead as _, BufReader, Write as _};
    use std::net::TcpListener;
    use std::sync::Mutex;

    /// What a fake service was asked.
    #[derive(Debug, Default, Clone)]
    struct Asked {
        line: String,
        headers: Vec<(String, String)>,
        body: String,
    }

    impl Asked {
        fn header(&self, name: &str) -> &str {
            self.headers
                .iter()
                .find(|(n, _)| n.eq_ignore_ascii_case(name))
                .map_or("", |(_, v)| v)
        }
    }

    /// Serves `answer(request)` to every request, and keeps what was asked.
    fn serve(
        answer: impl Fn(&Asked) -> (u16, &'static str, Vec<u8>) + Send + 'static,
    ) -> (String, Arc<Mutex<Vec<Asked>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let asked = Arc::new(Mutex::new(Vec::new()));
        let kept = asked.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request = Asked::default();
                reader.read_line(&mut request.line).unwrap();
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    let line = line.trim_end();
                    if line.is_empty() {
                        break;
                    }
                    let (name, value) = line.split_once(':').unwrap();
                    if name.eq_ignore_ascii_case("content-length") {
                        length = value.trim().parse().unwrap();
                    }
                    request
                        .headers
                        .push((name.to_string(), value.trim().to_string()));
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                request.body = String::from_utf8_lossy(&body).into_owned();
                let (status, kind, bytes) = answer(&request);
                kept.lock().unwrap().push(request);
                let mut stream = stream;
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    bytes.len()
                );
                let _ = stream.write_all(&bytes);
            }
        });
        (address, asked)
    }

    fn tone(rate: u32, seconds: f32) -> Vec<f32> {
        (0..(rate as f32 * seconds) as usize)
            .map(|n| (n as f32 * 220.0 * std::f32::consts::TAU / rate as f32).sin() * 0.5)
            .collect()
    }

    fn pcm_bytes(samples: &[f32]) -> Vec<u8> {
        samples
            .iter()
            .flat_map(|s| ((s * 32_767.0) as i16).to_le_bytes())
            .collect()
    }

    fn credentials(pairs: &[(&str, &str)]) -> Credentials {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn said(voice: &CloudVoice, credentials: &Credentials, speed: f32) -> Result<Vec<f32>> {
        let mut all = Vec::new();
        speak(voice, credentials, "Hello & <you>", speed, &mut |s| {
            all.extend_from_slice(s);
            true
        })?;
        Ok(all)
    }

    fn voice(provider: Provider, id: &str, language: &str, model: Option<&str>) -> CloudVoice {
        CloudVoice {
            provider,
            voice: id.into(),
            language: language.into(),
            model: model.map(str::to_string),
        }
    }

    fn about(seconds: f32, samples: &[f32]) {
        let length = samples.len() as f32 / RATE as f32;
        assert!((length - seconds).abs() < 0.02, "{length} s, not {seconds}");
        let peak = samples.iter().fold(0f32, |p, s| p.max(s.abs()));
        assert!((0.45..0.55).contains(&peak), "peak {peak}");
    }

    #[test]
    fn azure_speaks_ssml() {
        let (base, asked) = serve(|request| {
            if request.line.starts_with("GET") {
                (200, "application/json", br#"[{"ShortName":"en-US-AvaNeural","DisplayName":"Ava","Locale":"en-US","Gender":"Female"}]"#.to_vec())
            } else {
                (200, "audio/x-wav", pcm_bytes(&tone(24_000, 0.5)))
            }
        });
        let keys = credentials(&[(KEY, "k1"), (REGION, "eastus"), (ENDPOINT, &base)]);
        let voices = voices(Provider::Azure, &keys).unwrap();
        assert_eq!(voices[0].id, "en-US-AvaNeural");
        let chosen = voices[0].voice(Provider::Azure);
        about(0.5, &said(&chosen, &keys, 1.2).unwrap());
        let asked = asked.lock().unwrap();
        assert_eq!(asked[0].header("Ocp-Apim-Subscription-Key"), "k1");
        assert!(asked[1].line.starts_with("POST /cognitiveservices/v1 "));
        assert_eq!(
            asked[1].header("X-Microsoft-OutputFormat"),
            "raw-24khz-16bit-mono-pcm"
        );
        assert!(
            asked[1].body.contains("xml:lang='en-US'"),
            "{}",
            asked[1].body
        );
        assert!(asked[1].body.contains(
            "<voice name='en-US-AvaNeural'><prosody rate='+20%'>Hello &amp; &lt;you&gt;</prosody>"
        ));
    }

    #[test]
    fn polly_signs_and_resamples() {
        let (base, asked) = serve(|request| {
            if request.line.starts_with("GET") {
                (200, "application/json", br#"{"Voices":[{"Id":"Joanna","Name":"Joanna","LanguageCode":"en-US","Gender":"Female","SupportedEngines":["neural","standard"]}]}"#.to_vec())
            } else {
                (200, "audio/pcm", pcm_bytes(&tone(16_000, 1.0)))
            }
        });
        let keys = credentials(&[
            (ACCESS_KEY, "AKID"),
            (SECRET_KEY, "secret"),
            (REGION, "us-east-1"),
            (ENDPOINT, &base),
        ]);
        let voices = voices(Provider::Polly, &keys).unwrap();
        let chosen = voices[0].voice(Provider::Polly);
        assert_eq!(chosen.model.as_deref(), Some("neural"));
        about(1.0, &said(&chosen, &keys, 1.0).unwrap());
        let asked = asked.lock().unwrap();
        for request in asked.iter() {
            let auth = request.header("Authorization");
            assert!(
                auth.starts_with("AWS4-HMAC-SHA256 Credential=AKID/"),
                "{auth}"
            );
            assert!(auth.contains("/us-east-1/polly/aws4_request"));
        }
        let body: Value = serde_json::from_str(&asked[1].body).unwrap();
        assert_eq!(body["Engine"], "neural");
        assert_eq!(body["TextType"], "text");
        assert_eq!(body["Text"], "Hello & <you>");
    }

    #[test]
    fn google_decodes_base64_wav() {
        let wav = crate::wav::encode(&tone(24_000, 0.4), 24_000);
        let content = base64::engine::general_purpose::STANDARD.encode(wav);
        let answer = format!("{{\"audioContent\":\"{content}\"}}").into_bytes();
        let (base, asked) = serve(move |request| {
            if request.line.starts_with("GET") {
                (200, "application/json", br#"{"voices":[{"languageCodes":["en-GB"],"name":"en-GB-Neural2-A","ssmlGender":"FEMALE"}]}"#.to_vec())
            } else {
                (200, "application/json", Vec::new())
            }
        });
        let keys = credentials(&[(KEY, "gk"), (ENDPOINT, &base)]);
        let found = voices(Provider::Google, &keys).unwrap();
        assert_eq!(found[0].gender, "female");
        drop(base);
        // The second server answers with the sound.
        let (base, _) = serve(move |_| (200, "application/json", answer.clone()));
        let keys = credentials(&[(KEY, "gk"), (ENDPOINT, &base)]);
        about(
            0.4,
            &said(&found[0].voice(Provider::Google), &keys, 1.0).unwrap(),
        );
        assert!(asked.lock().unwrap()[0].line.contains("key=gk"));
    }

    #[test]
    fn elevenlabs_streams() {
        let (base, asked) = serve(|request| {
            if request.line.starts_with("GET") {
                (200, "application/json", br#"{"voices":[{"voice_id":"abc","name":"Rachel","labels":{"accent":"american","gender":"female"}}]}"#.to_vec())
            } else {
                (
                    200,
                    "application/octet-stream",
                    pcm_bytes(&tone(24_000, 0.6)),
                )
            }
        });
        let keys = credentials(&[(KEY, "xi"), (ENDPOINT, &base)]);
        let chosen = voices(Provider::ElevenLabs, &keys).unwrap()[0].voice(Provider::ElevenLabs);
        about(0.6, &said(&chosen, &keys, 1.0).unwrap());
        let asked = asked.lock().unwrap();
        assert!(asked[1]
            .line
            .starts_with("POST /v1/text-to-speech/abc/stream?output_format=pcm_24000"));
        assert_eq!(asked[1].header("xi-api-key"), "xi");
        let body: Value = serde_json::from_str(&asked[1].body).unwrap();
        assert_eq!(body["model_id"], "eleven_flash_v2_5");
    }

    #[test]
    fn uberduck_fetches_the_sound() {
        let wav = crate::wav::encode(&tone(22_050, 0.5), 22_050);
        let (base, asked) = serve(move |request| {
            let host = request.header("Host").to_string();
            if request.line.starts_with("GET /v1/voices") {
                (200, "application/json", br#"{"voices":[{"name":"polly_joanna","display_name":"Joanna","language":"english","gender":"female"}],"total":1}"#.to_vec())
            } else if request.line.starts_with("POST") {
                (
                    200,
                    "application/json",
                    format!("{{\"audio_url\":\"http://{host}/audio.wav\"}}").into_bytes(),
                )
            } else {
                (200, "audio/wav", wav.clone())
            }
        });
        let keys = credentials(&[(KEY, "ud"), (ENDPOINT, &base)]);
        let chosen = voices(Provider::Uberduck, &keys).unwrap()[0].voice(Provider::Uberduck);
        assert_eq!(chosen.voice, "polly_joanna");
        about(0.5, &said(&chosen, &keys, 1.0).unwrap());
        let asked = asked.lock().unwrap();
        assert_eq!(asked[1].header("Authorization"), "Bearer ud");
        assert!(asked[2].line.starts_with("GET /audio.wav"));
    }

    #[test]
    fn tiktok_decodes_mp3_or_says_why_not() {
        let (base, asked) = serve(|request| {
            if request.line.starts_with("GET /api/status") {
                (200, "text/plain", Vec::new())
            } else {
                (503, "text/plain", b"Service not available".to_vec())
            }
        });
        let keys = credentials(&[(ENDPOINT, &base)]);
        let list = voices(Provider::TikTok, &keys).unwrap();
        assert!(list.iter().any(|v| v.id == "en_us_001"));
        let err = said(&list[0].voice(Provider::TikTok), &keys, 1.0).unwrap_err();
        assert!(format!("{err}").contains("Service not available"), "{err}");
        let asked = asked.lock().unwrap();
        assert!(asked[1].line.starts_with("POST /api/generate "));
        assert_eq!(
            serde_json::from_str::<Value>(&asked[1].body).unwrap(),
            json!({"text": "Hello & <you>", "voice": "en_us_001"})
        );
    }

    #[test]
    fn refused_keys_are_explained() {
        let (base, _) = serve(|_| {
            (
                401,
                "application/json",
                br#"{"detail":{"status":"invalid_api_key","message":"Invalid API key"}}"#.to_vec(),
            )
        });
        let keys = credentials(&[(KEY, "bad"), (ENDPOINT, &base)]);
        let err = voices(Provider::ElevenLabs, &keys).unwrap_err();
        assert_eq!(
            format!("{err}"),
            "the key was refused (HTTP 401): Invalid API key"
        );
        let err = voices(Provider::Google, &credentials(&[])).unwrap_err();
        assert_eq!(format!("{err}"), "the key is missing");
    }

    #[test]
    fn the_backend_reads_saved_keys() {
        let dir = std::env::temp_dir().join(format!("transmogrify-secrets-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // Only this test uses the variable.
        std::env::set_var("TRANSMOGRIFY_SECRETS", dir.join("keys.toml"));
        let (base, _) = serve(|_| {
            (
                200,
                "application/octet-stream",
                pcm_bytes(&tone(24_000, 0.3)),
            )
        });
        let mut backend = CloudBackend::default();
        let params = VoiceParams {
            cloud: Some(Arc::new(voice(Provider::ElevenLabs, "abc", "", None))),
            ..VoiceParams::default()
        };
        assert!(backend.prepare(&params).is_err());
        secrets::store(
            Provider::ElevenLabs,
            &credentials(&[(KEY, "xi"), (ENDPOINT, &base)]),
        )
        .unwrap();
        backend.prepare(&params).unwrap();
        about(0.3, &backend.synthesize("Hi", &params).unwrap());
        secrets::forget(Provider::ElevenLabs).unwrap();
        assert!(secrets::load(Provider::ElevenLabs).unwrap().is_none());
        std::env::remove_var("TRANSMOGRIFY_SECRETS");
        let _ = std::fs::remove_dir_all(dir);
    }
}
