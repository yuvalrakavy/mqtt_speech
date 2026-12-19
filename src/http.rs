//! One HTTP request to an online service, with its answer read whole and bounded in size.
//! Time is bounded by the driver, which drops the request.

use std::time::Duration;

use reqwest::{redirect, Client, RequestBuilder};
use serde_json::Value;

use crate::key::Key;
use crate::service::{Failure, Reason};

/// The largest answer taken: the largest sound `sound_codec` converts.
const MAX_ANSWER: usize = 32 * 1024 * 1024;
/// How much of a service's own message a failure carries.
const MAX_DETAIL: usize = 300;

/// No redirects: a key goes to the service it belongs to and nowhere else.
pub fn client() -> Client {
    Client::builder()
        .redirect(redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .user_agent("mqtt_speech")
        .build()
        .expect("the HTTP client has a fixed, valid configuration")
}

/// A complete answer, whatever its status.
pub struct Reply {
    pub status: u16,
    pub body: Vec<u8>,
}

impl Reply {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }

    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

pub async fn send(request: RequestBuilder) -> Result<Reply, Failure> {
    let unreachable = |e: reqwest::Error| Failure::new(Reason::Unreachable, e.without_url().to_string());
    // WAIT: speech-service
    let mut response = request.send().await.map_err(unreachable)?;
    let status = response.status().as_u16();
    let mut body = Vec::new();
    // WAIT: speech-service
    while let Some(chunk) = response.chunk().await.map_err(unreachable)? {
        if body.len() + chunk.len() > MAX_ANSWER {
            return Err(Failure::new(Reason::ServiceFailed, "the service sent more than 32 MB"));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(Reply { status, body })
}

/// What a service said when it refused.
pub struct Refusal<'a> {
    pub reason: Reason,
    pub status: u16,
    /// The service's name for the error.
    pub code: &'a str,
    pub message: &'a str,
}

impl Refusal<'_> {
    /// The failure to report. The service's own message may quote what it was sent, so it is used
    /// only when that held no text to speak (`quotable`), cut short and without the key.
    pub fn failure(&self, quotable: bool, key: &Key) -> Failure {
        let message: String = key.scrub(self.message).chars().take(MAX_DETAIL).collect();
        let named = !self.code.is_empty() && self.code.len() <= 60 && self.code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
        let detail = match (quotable && !message.is_empty(), named) {
            (true, _) => message,
            (false, true) => format!("the service answered {} ({})", self.status, self.code),
            (false, false) => format!("the service answered {}", self.status),
        };
        Failure::new(self.reason, detail)
    }
}
