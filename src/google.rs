//! Google Cloud Text-to-Speech.

use std::path::PathBuf;

use base64::Engine;
use reqwest::{Client, RequestBuilder};
use serde_json::{json, Value};

use crate::http::{self, Reply};
use crate::key::Key;
use crate::service::{language_of, Answer, Catalog, Failure, Reason, Service, Setting, Speech, Voice};

pub const URL: &str = "https://texttospeech.googleapis.com";

/// Google's families of voices, the best first. A voice of another family comes after them.
const FAMILIES: [&str; 5] = ["Chirp3-HD", "Neural2", "Wavenet", "Standard", "Studio"];

pub struct Google {
    url: String,
    key_file: PathBuf,
    client: Client,
}

impl Google {
    pub fn new(url: &str, key_file: PathBuf) -> Google {
        Google { url: url.to_owned(), key_file, client: http::client() }
    }

    /// `quotable`: the request holds no text to speak.
    async fn send(&self, request: RequestBuilder, key: &Key, quotable: bool) -> Result<Value, Failure> {
        let reply = http::send(request.header("X-Goog-Api-Key", key.header()?)).await?;
        if reply.ok() {
            return Ok(reply.json());
        }
        Err(refusal(&reply, key, quotable))
    }
}

fn refusal(reply: &Reply, key: &Key, quotable: bool) -> Failure {
    let body = reply.json();
    let error = &body["error"];
    let bad_key = error["details"].as_array().is_some_and(|all| all.iter().any(|d| d["reason"] == "API_KEY_INVALID"));
    let reason = match reply.status {
        _ if bad_key => Reason::Unauthorized,
        401 | 403 => Reason::Unauthorized,
        429 => Reason::LimitReached,
        _ => Reason::ServiceFailed,
    };
    let text = |name: &str| error[name].as_str().unwrap_or("");
    http::Refusal { reason, status: reply.status, code: text("status"), message: text("message") }.failure(quotable, key)
}

/// A voice named `he-IL-Chirp3-HD-Kore`. Google also lists voices by a bare name, which need a
/// model this bridge does not ask for: those are left out.
fn voice(entry: &Value) -> Option<Voice> {
    let id = entry["name"].as_str()?;
    let tag = entry["languageCodes"].as_array()?.iter().filter_map(Value::as_str).find(|tag| id.starts_with(&format!("{tag}-")))?;
    let (family, name) = id[tag.len() + 1..].rsplit_once('-')?;
    let language = language_of(tag);
    let mut settings = vec![Setting::number("speed", 0.25, 2.0, 1.0)];
    if !family.starts_with("Chirp") {
        settings.push(Setting::number("pitch", -20.0, 20.0, 0.0));
    }
    let name = format!("{name} ({tag}, {family})");
    Some(Voice { id: id.to_owned(), name, languages: vec![language.clone()], native: vec![language], settings })
}

/// The better family first, then the largest country of the language, then the name.
fn rank(voice: &Voice) -> (usize, bool, String) {
    let family = FAMILIES.iter().position(|family| voice.id.contains(family)).unwrap_or(FAMILIES.len());
    let main = ["en-US", "es-ES", "pt-BR", "fr-FR", "de-DE"].iter().any(|tag| voice.id.starts_with(tag));
    (family, !main, voice.id.clone())
}

/// The `languageCode` a voice is asked for with: the first two parts of its name.
fn tag_of(voice: &str) -> &str {
    voice.match_indices('-').nth(1).map_or(voice, |(end, _)| &voice[..end])
}

impl Service for Google {
    fn name(&self) -> &'static str {
        "google"
    }

    fn load(&self) -> Answer<'_, Catalog> {
        Box::pin(async {
            let key = Key::read(&self.key_file).await?;
            // WAIT: speech-service
            let answer = self.send(self.client.get(format!("{}/v1/voices", self.url)), &key, true).await?;
            let mut voices: Vec<Voice> = answer["voices"].as_array().into_iter().flatten().filter_map(voice).collect();
            if voices.is_empty() {
                return Err(Failure::new(Reason::ServiceFailed, "Google listed no voices"));
            }
            voices.sort_by_cached_key(rank);
            Ok(Catalog { voices })
        })
    }

    fn speak<'a>(&'a self, speech: Speech<'a>) -> Answer<'a, Vec<u8>> {
        Box::pin(async move {
            let key = Key::read(&self.key_file).await?;
            // LINEAR16 is a WAV file. Google's own MP3 is 32 kbps, which is heard.
            let mut audio = json!({"audioEncoding": "LINEAR16", "speakingRate": speech.number("speed", 1.0)});
            if speech.options.contains_key("pitch") {
                audio["pitch"] = speech.number("pitch", 0.0).into();
            }
            let body = json!({
                "input": {"text": speech.text},
                "voice": {"languageCode": tag_of(&speech.voice.id), "name": speech.voice.id},
                "audioConfig": audio,
            });
            // WAIT: speech-service
            let answer = self.send(self.client.post(format!("{}/v1/text:synthesize", self.url)).json(&body), &key, false).await?;
            let audio = answer["audioContent"].as_str().unwrap_or("");
            base64::engine::general_purpose::STANDARD
                .decode(audio)
                .ok()
                .filter(|bytes| !bytes.is_empty())
                .ok_or_else(|| Failure::new(Reason::ServiceFailed, "Google sent no audio"))
        })
    }
}
