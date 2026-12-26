//! Translation: what is said or typed, put into another language before a
//! voice speaks it.
//!
//! The services are reached over the internet, phrase by phrase:
//!
//! - **DeepL**, with a free or paid API key.
//! - **Google Cloud** Translation (Basic), with an API key.
//! - **Microsoft Azure** AI Translator, with a key and region.
//! - **LibreTranslate**, a public server or one of your own.
//! - **MyMemory**, free without a key (with a daily limit).
//!
//! Keys are kept in the keyring, like those of online voices.

use std::collections::BTreeMap;

use anyhow::{anyhow, bail, Context as _, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::cloud::secrets::{self, Account};
use crate::cloud::{self, Credentials, Field, ENDPOINT, KEY, REGION};

/// Who translates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    DeepL,
    Google,
    Azure,
    LibreTranslate,
    MyMemory,
}

/// The e-mail address MyMemory allows more words a day for.
pub const EMAIL: &str = "email";

const fn field(key: &'static str, secret: bool, optional: bool) -> Field {
    Field {
        key,
        secret,
        optional,
    }
}

impl Provider {
    pub const ALL: [Provider; 5] = [
        Provider::DeepL,
        Provider::Google,
        Provider::Azure,
        Provider::LibreTranslate,
        Provider::MyMemory,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Provider::DeepL => "deepl",
            Provider::Google => "google",
            Provider::Azure => "azure",
            Provider::LibreTranslate => "libretranslate",
            Provider::MyMemory => "mymemory",
        }
    }

    /// Whether it works without filling anything in.
    pub fn needs_nothing(self) -> bool {
        self.fields().iter().all(|f| f.optional)
    }

    fn default_endpoint(self) -> &'static str {
        match self {
            Provider::DeepL => "https://api.deepl.com",
            Provider::Google => "https://translation.googleapis.com",
            Provider::Azure => "https://api.cognitive.microsofttranslator.com",
            Provider::LibreTranslate => "https://libretranslate.com",
            Provider::MyMemory => "https://api.mymemory.translated.net",
        }
    }
}

impl Account for Provider {
    fn secret_id(self) -> &'static str {
        match self {
            Provider::DeepL => "translate-deepl",
            Provider::Google => "translate-google",
            Provider::Azure => "translate-azure",
            Provider::LibreTranslate => "translate-libretranslate",
            Provider::MyMemory => "translate-mymemory",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Provider::DeepL => "DeepL",
            Provider::Google => "Google Cloud",
            Provider::Azure => "Microsoft Azure",
            Provider::LibreTranslate => "LibreTranslate",
            Provider::MyMemory => "MyMemory",
        }
    }

    fn fields(self) -> &'static [Field] {
        const ONE_KEY: [Field; 1] = [field(KEY, true, false)];
        const AZURE: [Field; 2] = [field(KEY, true, false), field(REGION, false, true)];
        const LIBRE: [Field; 2] = [field(ENDPOINT, false, true), field(KEY, true, true)];
        const MYMEMORY: [Field; 1] = [field(EMAIL, false, true)];
        match self {
            Provider::DeepL | Provider::Google => &ONE_KEY,
            Provider::Azure => &AZURE,
            Provider::LibreTranslate => &LIBRE,
            Provider::MyMemory => &MYMEMORY,
        }
    }

    fn keys_page(self) -> &'static str {
        match self {
            Provider::DeepL => "https://www.deepl.com/your-account/keys",
            Provider::Google => "https://console.cloud.google.com/apis/credentials",
            Provider::Azure => {
                "https://portal.azure.com/#create/Microsoft.CognitiveServicesTextTranslation"
            }
            Provider::LibreTranslate => "https://portal.libretranslate.com",
            Provider::MyMemory => "https://mymemory.translated.net/doc/usagelimits.php",
        }
    }
}

/// A language to translate into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Language {
    /// ISO 639-1, with a region or script where services need one.
    pub code: &'static str,
    /// In English; the app translates it.
    pub name: &'static str,
    /// Qwen3-TTS's name for it, if it speaks it.
    pub qwen: Option<&'static str>,
}

/// Marks a name for translation in the app; it stays English here.
const fn label(text: &'static str) -> &'static str {
    text
}

const fn language(code: &'static str, name: &'static str, qwen: Option<&'static str>) -> Language {
    Language { code, name, qwen }
}

/// The languages every service here can translate into.
pub const LANGUAGES: [Language; 22] = [
    language("ar", label("Arabic"), None),
    language("zh", label("Chinese (Simplified)"), Some("chinese")),
    language("cs", label("Czech"), None),
    language("nl", label("Dutch"), None),
    language("en", label("English"), Some("english")),
    language("fi", label("Finnish"), None),
    language("fr", label("French"), Some("french")),
    language("de", label("German"), Some("german")),
    language("el", label("Greek"), None),
    language("hi", label("Hindi"), None),
    language("hu", label("Hungarian"), None),
    language("id", label("Indonesian"), None),
    language("it", label("Italian"), Some("italian")),
    language("ja", label("Japanese"), Some("japanese")),
    language("ko", label("Korean"), Some("korean")),
    language("pl", label("Polish"), None),
    language("pt-BR", label("Portuguese (Brazil)"), Some("portuguese")),
    language("ru", label("Russian"), Some("russian")),
    language("es", label("Spanish"), Some("spanish")),
    language("sv", label("Swedish"), None),
    language("tr", label("Turkish"), None),
    language("uk", label("Ukrainian"), None),
];

pub fn find_language(code: &str) -> Option<&'static Language> {
    LANGUAGES.iter().find(|l| l.code.eq_ignore_ascii_case(code))
}

/// How a preset translates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Translation {
    pub provider: Provider,
    /// A [`Language::code`].
    pub to: String,
}

impl Translation {
    pub fn language(&self) -> Option<&'static Language> {
        find_language(&self.to)
    }
}

/// What to send, as [`request`] makes it.
#[derive(Debug, PartialEq)]
struct Request {
    url: String,
    headers: Vec<(&'static str, String)>,
    /// None for a GET.
    body: Option<Value>,
}

fn endpoint(provider: Provider, credentials: &Credentials) -> String {
    let given = credentials.get(ENDPOINT).map_or("", |e| e.trim());
    let base = if !given.is_empty() {
        given.to_string()
    } else if provider == Provider::DeepL
        && credentials
            .get(KEY)
            .is_some_and(|k| k.trim().ends_with(":fx"))
    {
        // Free keys have an address of their own.
        "https://api-free.deepl.com".to_string()
    } else {
        provider.default_endpoint().to_string()
    };
    base.trim_end_matches('/').to_string()
}

fn key(credentials: &Credentials) -> Result<&str> {
    credentials
        .get(KEY)
        .map(|k| k.trim())
        .filter(|k| !k.is_empty())
        .ok_or_else(|| anyhow!("no key is saved for the translation service"))
}

/// Each service's own code for a language.
fn code_for(provider: Provider, code: &str) -> String {
    match (provider, code) {
        (Provider::DeepL, "en") => "EN-US".into(),
        (Provider::DeepL, "zh") => "ZH-HANS".into(),
        (Provider::DeepL, other) => other.to_uppercase(),
        (Provider::Azure, "zh") => "zh-Hans".into(),
        (Provider::Azure, "pt-BR") => "pt".into(),
        (Provider::Google, "zh") => "zh-CN".into(),
        (Provider::LibreTranslate, "zh") => "zh-Hans".into(),
        (Provider::LibreTranslate, "pt-BR") => "pt-BR".into(),
        (Provider::MyMemory, "zh") => "zh-CN".into(),
        (_, other) => other.into(),
    }
}

fn request(provider: Provider, credentials: &Credentials, text: &str, to: &str) -> Result<Request> {
    let base = endpoint(provider, credentials);
    let target = code_for(provider, to);
    Ok(match provider {
        Provider::DeepL => Request {
            url: format!("{base}/v2/translate"),
            headers: vec![(
                "Authorization",
                format!("DeepL-Auth-Key {}", key(credentials)?),
            )],
            body: Some(json!({ "text": [text], "target_lang": target })),
        },
        Provider::Google => Request {
            url: format!(
                "{base}/language/translate/v2?key={}",
                urlencoding(key(credentials)?)
            ),
            headers: Vec::new(),
            body: Some(json!({ "q": text, "target": target, "format": "text" })),
        },
        Provider::Azure => {
            let mut headers = vec![("Ocp-Apim-Subscription-Key", key(credentials)?.to_string())];
            if let Some(region) = credentials
                .get(REGION)
                .map(|r| r.trim())
                .filter(|r| !r.is_empty())
            {
                headers.push(("Ocp-Apim-Subscription-Region", region.to_string()));
            }
            Request {
                url: format!(
                    "{base}/translate?api-version=3.0&to={}",
                    urlencoding(&target)
                ),
                headers,
                body: Some(json!([{ "Text": text }])),
            }
        }
        Provider::LibreTranslate => {
            let mut body =
                json!({ "q": text, "source": "auto", "target": target, "format": "text" });
            if let Some(key) = credentials
                .get(KEY)
                .map(|k| k.trim())
                .filter(|k| !k.is_empty())
            {
                body["api_key"] = json!(key);
            }
            Request {
                url: format!("{base}/translate"),
                headers: Vec::new(),
                body: Some(body),
            }
        }
        Provider::MyMemory => {
            // It wants to know the language spoken; speech is recognized
            // in English.
            let mut url = format!(
                "{base}/get?q={}&langpair=en|{}",
                urlencoding(text),
                urlencoding(&target)
            );
            if let Some(email) = credentials
                .get(EMAIL)
                .map(|e| e.trim())
                .filter(|e| !e.is_empty())
            {
                url.push_str(&format!("&de={}", urlencoding(email)));
            }
            Request {
                url,
                headers: Vec::new(),
                body: None,
            }
        }
    })
}

/// The translation in a service's answer.
fn answer(provider: Provider, value: &Value) -> Result<String> {
    let found = match provider {
        Provider::DeepL => value.pointer("/translations/0/text"),
        Provider::Google => value.pointer("/data/translations/0/translatedText"),
        Provider::Azure => value.pointer("/0/translations/0/text"),
        Provider::LibreTranslate => value.pointer("/translatedText"),
        Provider::MyMemory => {
            let status = value.get("responseStatus").and_then(|s| {
                s.as_u64()
                    .or_else(|| s.as_str().and_then(|s| s.parse().ok()))
            });
            if status.is_some_and(|s| s != 200) {
                let said = value
                    .pointer("/responseDetails")
                    .and_then(Value::as_str)
                    .unwrap_or("the request was refused");
                bail!("MyMemory: {said}");
            }
            let text = value.pointer("/responseData/translatedText");
            // Running out is told in place of a translation.
            if text
                .and_then(Value::as_str)
                .is_some_and(|t| t.starts_with("MYMEMORY WARNING"))
            {
                bail!("MyMemory's free translations for today are used up");
            }
            text
        }
    };
    let text = found
        .and_then(Value::as_str)
        .context("the answer has no translation")?;
    // Google answers in HTML even for text, at times.
    Ok(unescape(text).trim().to_string())
}

fn unescape(text: &str) -> String {
    text.replace("&#39;", "'")
        .replace("&quot;", "\"")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

fn urlencoding(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Translates phrases, keeping the last ones: the same words are often
/// guessed and then said.
pub struct Translator {
    agent: ureq::Agent,
    credentials: BTreeMap<Provider, Credentials>,
    recent: Vec<((Provider, String, String), String)>,
}

impl Default for Translator {
    fn default() -> Self {
        Self::new()
    }
}

impl Translator {
    const RECENT: usize = 16;

    pub fn new() -> Self {
        Self {
            agent: cloud::agent(),
            credentials: BTreeMap::new(),
            recent: Vec::new(),
        }
    }

    /// Forgets the keys read so far, after they changed.
    pub fn forget_keys(&mut self) {
        self.credentials.clear();
    }

    pub fn translate(&mut self, text: &str, translation: &Translation) -> Result<String> {
        let text = text.trim();
        if text.is_empty() {
            return Ok(String::new());
        }
        let wanted = (
            translation.provider,
            translation.to.clone(),
            text.to_string(),
        );
        if let Some((_, done)) = self.recent.iter().find(|(asked, _)| *asked == wanted) {
            return Ok(done.clone());
        }
        let provider = translation.provider;
        let credentials = match self.credentials.entry(provider) {
            std::collections::btree_map::Entry::Occupied(saved) => saved.into_mut(),
            std::collections::btree_map::Entry::Vacant(place) => {
                place.insert(secrets::load(provider)?.unwrap_or_default())
            }
        };
        let request = request(provider, credentials, text, &translation.to)?;
        let mut call = match request.body {
            Some(_) => self.agent.post(&request.url),
            None => self.agent.get(&request.url),
        };
        for (name, value) in &request.headers {
            call = call.set(name, value);
        }
        let response = match request.body {
            Some(body) => call
                .set("Content-Type", "application/json")
                .send_bytes(&serde_json::to_vec(&body)?),
            None => call.call(),
        }
        .map_err(cloud::failure)?;
        let done = answer(provider, &cloud::json_of(response)?)?;
        if self.recent.len() >= Self::RECENT {
            self.recent.remove(0);
        }
        self.recent.push((wanted, done.clone()));
        Ok(done)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keyed(key: &str) -> Credentials {
        [(KEY.to_string(), key.to_string())].into()
    }

    #[test]
    fn deepl_free_keys_have_their_own_address() {
        let free = request(Provider::DeepL, &keyed("abc:fx"), "hi", "de").unwrap();
        assert_eq!(free.url, "https://api-free.deepl.com/v2/translate");
        assert_eq!(free.headers[0].1, "DeepL-Auth-Key abc:fx");
        assert_eq!(free.body.unwrap()["target_lang"], "DE");
        let paid = request(Provider::DeepL, &keyed("abc"), "hi", "zh").unwrap();
        assert_eq!(paid.url, "https://api.deepl.com/v2/translate");
        assert_eq!(paid.body.unwrap()["target_lang"], "ZH-HANS");
    }

    #[test]
    fn requests_name_the_language_as_each_service_does() {
        let google = request(Provider::Google, &keyed("k y"), "hello", "zh").unwrap();
        assert_eq!(
            google.url,
            "https://translation.googleapis.com/language/translate/v2?key=k%20y"
        );
        assert_eq!(google.body.unwrap()["target"], "zh-CN");

        let mut azure_key = keyed("k");
        azure_key.insert(REGION.into(), "eastus".into());
        let azure = request(Provider::Azure, &azure_key, "hello", "zh").unwrap();
        assert!(azure.url.ends_with("to=zh-Hans"));
        assert_eq!(azure.headers.len(), 2);

        let libre = request(Provider::LibreTranslate, &Credentials::new(), "hi", "es").unwrap();
        assert_eq!(libre.url, "https://libretranslate.com/translate");
        assert!(libre.body.unwrap().get("api_key").is_none());

        let mut own: Credentials =
            [(ENDPOINT.to_string(), "http://localhost:5000/".to_string())].into();
        own.insert(EMAIL.into(), "me@example.com".into());
        let mine = request(Provider::LibreTranslate, &own, "hi", "es").unwrap();
        assert_eq!(mine.url, "http://localhost:5000/translate");

        let memory = request(Provider::MyMemory, &own, "how are you?", "fr").unwrap();
        assert_eq!(
            memory.url,
            "http://localhost:5000/get?q=how%20are%20you%3F&langpair=en|fr&de=me%40example.com"
        );
        assert!(memory.body.is_none());

        assert!(request(Provider::DeepL, &Credentials::new(), "hi", "de").is_err());
    }

    #[test]
    fn answers_are_read() {
        let deepl = json!({"translations": [{"detected_source_language": "EN", "text": "Hallo"}]});
        assert_eq!(answer(Provider::DeepL, &deepl).unwrap(), "Hallo");
        let google = json!({"data": {"translations": [{"translatedText": "l&#39;eau"}]}});
        assert_eq!(answer(Provider::Google, &google).unwrap(), "l'eau");
        let azure = json!([{"translations": [{"text": "Hola", "to": "es"}]}]);
        assert_eq!(answer(Provider::Azure, &azure).unwrap(), "Hola");
        let libre = json!({"translatedText": " Ciao "});
        assert_eq!(answer(Provider::LibreTranslate, &libre).unwrap(), "Ciao");
        let memory = json!({"responseData": {"translatedText": "Salut"}, "responseStatus": 200});
        assert_eq!(answer(Provider::MyMemory, &memory).unwrap(), "Salut");
        let limited = json!({"responseData": {"translatedText": "MYMEMORY WARNING"}, "responseStatus": "429", "responseDetails": "quota"});
        assert!(answer(Provider::MyMemory, &limited).is_err());
        let used_up = json!({"responseData": {"translatedText": "MYMEMORY WARNING: YOU USED ALL AVAILABLE FREE TRANSLATIONS FOR TODAY."}, "responseStatus": 200});
        assert!(answer(Provider::MyMemory, &used_up).is_err());
        assert!(answer(Provider::DeepL, &json!({})).is_err());
    }

    #[test]
    fn every_language_is_found() {
        for language in LANGUAGES {
            assert_eq!(find_language(language.code), Some(&language));
        }
        assert!(Provider::MyMemory.needs_nothing());
        assert!(Provider::LibreTranslate.needs_nothing());
        assert!(!Provider::DeepL.needs_nothing());
    }
}
