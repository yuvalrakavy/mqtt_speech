//! What a `speak` or `voices` command asks for, checked for everything that needs no service.

use mqtt_bridge_kit::CommandCall;
use serde_json::{Map, Value};

use crate::service::{Failure, Reason};

/// The longest text, in characters.
pub const MAX_TEXT: usize = 1000;
/// The largest `options`, in bytes of JSON.
pub const MAX_OPTIONS: usize = 4000;

#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    Speak { service: String, language: String, text: String, voice: Option<String>, options: Map<String, Value> },
    Voices { service: String, language: String },
}

impl Request {
    pub fn service(&self) -> &str {
        match self {
            Request::Speak { service, .. } | Request::Voices { service, .. } => service,
        }
    }

    pub fn parse(call: &CommandCall) -> Result<Request, Failure> {
        let malformed = |what: String| Failure::new(Reason::Malformed, what);
        let given = |name: &str| call.params.get(name).filter(|value| !value.is_null());
        let string = |name: &str| match given(name) {
            Some(Value::String(text)) if !text.trim().is_empty() => Ok(text.clone()),
            Some(_) => Err(malformed(format!("{name} must be text"))),
            None => Err(malformed(format!("{name} is missing"))),
        };
        let (service, language) = (string("service")?, string("language")?);
        match call.command.as_str() {
            "voices" => Ok(Request::Voices { service, language }),
            "speak" => {
                let text = string("text")?;
                let length = text.chars().count();
                if length > MAX_TEXT {
                    return Err(Failure::new(Reason::TextTooLong, format!("the text has {length} characters; the limit is {MAX_TEXT}")));
                }
                let voice = given("voice").map(|_| string("voice")).transpose()?;
                let options = match given("options") {
                    None => Map::new(),
                    Some(Value::Object(options)) if Value::Object(options.clone()).to_string().len() <= MAX_OPTIONS => options.clone(),
                    Some(Value::Object(_)) => return Err(Failure::new(Reason::InvalidOption, format!("options are over {MAX_OPTIONS} bytes"))),
                    Some(_) => return Err(Failure::new(Reason::InvalidOption, "options must be a JSON object")),
                };
                Ok(Request::Speak { service, language, text, voice, options })
            }
            other => Err(malformed(format!("there is no command {other}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse(command: &str, params: Value) -> Result<Request, Failure> {
        let Value::Object(params) = params else { panic!("params are an object") };
        Request::parse(&CommandCall { command: command.into(), params: params.into_iter().collect() })
    }

    fn speak(change: Value) -> Result<Request, Failure> {
        let mut params = json!({"service": "google", "language": "he", "text": "הדלת פתוחה"});
        for (name, value) in change.as_object().unwrap() {
            params[name] = value.clone();
        }
        parse("speak", params)
    }

    #[test]
    fn a_plain_request_needs_no_voice_or_options() {
        let Request::Speak { text, voice, options, .. } = speak(json!({"voice": null})).unwrap() else { panic!() };
        assert_eq!((text.as_str(), voice, options.len()), ("הדלת פתוחה", None, 0));
        assert_eq!(parse("voices", json!({"service": "local", "language": "en"})).unwrap().service(), "local");
    }

    #[test]
    fn the_text_limit_counts_characters_not_bytes() {
        assert!(speak(json!({"text": "ש".repeat(1000)})).is_ok());
        assert_eq!(speak(json!({"text": "ש".repeat(1001)})).unwrap_err().reason, Reason::TextTooLong);
    }

    #[test]
    fn what_cannot_be_served_names_its_reason() {
        let cases = [
            (json!({"text": "  \n"}), Reason::Malformed),
            (json!({"text": 5}), Reason::Malformed),
            (json!({"text": null}), Reason::Malformed),
            (json!({"service": ""}), Reason::Malformed),
            (json!({"language": null}), Reason::Malformed),
            (json!({"voice": 3}), Reason::Malformed),
            (json!({"options": [1]}), Reason::InvalidOption),
            (json!({"options": {"a": "x".repeat(4000)}}), Reason::InvalidOption),
        ];
        for (change, reason) in cases {
            assert_eq!(speak(change.clone()).unwrap_err().reason, reason, "{change}");
        }
    }
}
