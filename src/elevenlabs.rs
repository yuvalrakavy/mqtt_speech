//! ElevenLabs.

use std::path::PathBuf;

use reqwest::{Client, RequestBuilder};
use serde_json::{json, Value};

use crate::http::{self, Reply};
use crate::key::Key;
use crate::service::{language_of, Answer, Catalog, Failure, Reason, Service, Setting, Speech, Voice};

pub const URL: &str = "https://api.elevenlabs.io";
/// The model that speaks Hebrew and takes the longest text this bridge accepts.
pub const MODEL: &str = "eleven_v3";

/// How steadily a voice speaks. The newer models take only these three values.
const STABILITY: [(&str, f64); 3] = [("creative", 0.0), ("natural", 0.5), ("robust", 1.0)];
/// At most this many pages of a hundred voices.
const MAX_PAGES: usize = 10;

pub struct ElevenLabs {
    url: String,
    key_file: PathBuf,
    model: String,
    client: Client,
}

impl ElevenLabs {
    pub fn new(url: &str, key_file: PathBuf, model: &str) -> ElevenLabs {
        ElevenLabs { url: url.to_owned(), key_file, model: model.to_owned(), client: http::client() }
    }

    /// `quotable`: the request holds no text to speak.
    async fn send(&self, request: RequestBuilder, key: &Key, quotable: bool) -> Result<Reply, Failure> {
        let reply = http::send(request.header("xi-api-key", key.header()?)).await?;
        if reply.ok() {
            return Ok(reply);
        }
        Err(refusal(&reply, key, quotable))
    }

    /// The language codes the model speaks.
    async fn languages(&self, key: &Key) -> Result<Vec<String>, Failure> {
        // WAIT: speech-service
        let models = self.send(self.client.get(format!("{}/v1/models", self.url)), key, true).await?.json();
        let Some(model) = models.as_array().into_iter().flatten().find(|m| m["model_id"] == self.model.as_str()) else {
            return Err(Failure::new(Reason::ServiceFailed, format!("ElevenLabs has no model {}", self.model)));
        };
        let codes = model["languages"].as_array().into_iter().flatten();
        Ok(codes.filter_map(|l| l["language_id"].as_str()).map(language_of).collect())
    }

    async fn voices(&self, key: &Key) -> Result<Vec<Value>, Failure> {
        let mut found = Vec::new();
        let mut next: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let mut request = self.client.get(format!("{}/v2/voices", self.url)).query(&[("page_size", "100")]);
            if let Some(token) = &next {
                request = request.query(&[("next_page_token", token)]);
            }
            // WAIT: speech-service
            let mut page = self.send(request, key, true).await?.json();
            if let Value::Array(voices) = page["voices"].take() {
                found.extend(voices);
            }
            next = page["next_page_token"].as_str().filter(|_| page["has_more"] == true).map(str::to_owned);
            if next.is_none() {
                break;
            }
        }
        Ok(found)
    }
}

fn refusal(reply: &Reply, key: &Key, quotable: bool) -> Failure {
    let body = reply.json();
    let detail = &body["detail"];
    let status = detail["status"].as_str().or(detail["code"].as_str()).unwrap_or("");
    let reason = match (reply.status, status) {
        (_, "quota_exceeded") | (402 | 429, _) => Reason::LimitReached,
        (_, "voice_not_found") => Reason::UnsupportedVoice,
        (401 | 403, _) => Reason::Unauthorized,
        _ => Reason::ServiceFailed,
    };
    let message = detail["message"].as_str().or(detail.as_str()).unwrap_or(status);
    http::Refusal { reason, status: reply.status, code: status, message }.failure(quotable, key)
}

/// Every voice speaks every language of the model; it is native to the ones it is verified in.
fn voice(entry: &Value, languages: &[String]) -> Option<Voice> {
    let verified = entry["verified_languages"].as_array().into_iter().flatten();
    let mut native: Vec<String> = verified.filter_map(|l| l["language"].as_str()).map(language_of).collect();
    if native.is_empty() {
        native.extend(entry["labels"]["language"].as_str().map(language_of));
    }
    let values: &'static [&'static str] = &["creative", "natural", "robust"];
    Some(Voice {
        id: entry["voice_id"].as_str()?.to_owned(),
        name: entry["name"].as_str()?.to_owned(),
        languages: languages.to_vec(),
        native,
        settings: vec![
            Setting::number("speed", 0.7, 1.2, 1.0),
            Setting::choice("stability", values, "natural"),
            Setting::number("similarity", 0.0, 1.0, 0.75),
        ],
    })
}

impl Service for ElevenLabs {
    fn name(&self) -> &'static str {
        "elevenlabs"
    }

    fn load(&self) -> Answer<'_, Catalog> {
        Box::pin(async {
            let key = Key::read(&self.key_file).await?;
            // WAIT: speech-service
            let (languages, voices) = tokio::try_join!(self.languages(&key), self.voices(&key))?;
            let voices: Vec<Voice> = voices.iter().filter_map(|entry| voice(entry, &languages)).collect();
            if voices.is_empty() || languages.is_empty() {
                return Err(Failure::new(Reason::ServiceFailed, "the ElevenLabs account has no voices"));
            }
            Ok(Catalog { voices })
        })
    }

    fn speak<'a>(&'a self, speech: Speech<'a>) -> Answer<'a, Vec<u8>> {
        Box::pin(async move {
            let key = Key::read(&self.key_file).await?;
            let chosen = speech.choice("stability", "natural");
            let stability = STABILITY.iter().find(|(name, _)| *name == chosen).map_or(0.5, |(_, value)| *value);
            let body = json!({
                "text": speech.text,
                "model_id": self.model,
                "language_code": speech.language,
                "voice_settings": {
                    "stability": stability,
                    "similarity_boost": speech.number("similarity", 0.75),
                    "speed": speech.number("speed", 1.0),
                },
            });
            // The id is in the catalog, so it is ElevenLabs' own and safe in a path.
            let url = format!("{}/v1/text-to-speech/{}?output_format=mp3_44100_96", self.url, speech.voice.id);
            // WAIT: speech-service
            let reply = self.send(self.client.post(url).json(&body), &key, false).await?;
            if reply.body.is_empty() {
                return Err(Failure::new(Reason::ServiceFailed, "ElevenLabs sent no audio"));
            }
            Ok(reply.body)
        })
    }
}
