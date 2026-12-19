//! What every speech service is to the driver: a catalog of voices, and text in, audio out.

use std::fmt;
use std::future::Future;
use std::pin::Pin;

use serde_json::{json, Map, Value};

/// Why a request failed, as the contract names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    NotSetUp,
    Unauthorized,
    Unreachable,
    LimitReached,
    Busy,
    ServiceFailed,
    UnsupportedLanguage,
    UnsupportedVoice,
    InvalidOption,
    TextTooLong,
    Malformed,
}

impl Reason {
    pub fn as_str(self) -> &'static str {
        match self {
            Reason::NotSetUp => "not_set_up",
            Reason::Unauthorized => "unauthorized",
            Reason::Unreachable => "unreachable",
            Reason::LimitReached => "limit_reached",
            Reason::Busy => "busy",
            Reason::ServiceFailed => "service_failed",
            Reason::UnsupportedLanguage => "unsupported_language",
            Reason::UnsupportedVoice => "unsupported_voice",
            Reason::InvalidOption => "invalid_option",
            Reason::TextTooLong => "text_too_long",
            Reason::Malformed => "malformed",
        }
    }
}

/// A failed request. The detail is for a person; it never holds a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub reason: Reason,
    pub detail: String,
}

impl Failure {
    pub fn new(reason: Reason, detail: impl Into<String>) -> Failure {
        Failure { reason, detail: detail.into() }
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.reason.as_str(), self.detail)
    }
}

/// A setting a voice takes.
#[derive(Debug, Clone, PartialEq)]
pub struct Setting {
    pub name: &'static str,
    pub kind: Kind,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    Number { min: f64, max: f64, default: f64 },
    Choice { values: &'static [&'static str], default: &'static str },
}

impl Setting {
    pub fn number(name: &'static str, min: f64, max: f64, default: f64) -> Setting {
        Setting { name, kind: Kind::Number { min, max, default } }
    }

    pub fn choice(name: &'static str, values: &'static [&'static str], default: &'static str) -> Setting {
        Setting { name, kind: Kind::Choice { values, default } }
    }

    fn describe(&self) -> Value {
        match &self.kind {
            Kind::Number { min, max, default } => json!({"name": self.name, "kind": "number", "min": min, "max": max, "default": default}),
            Kind::Choice { values, default } => json!({"name": self.name, "kind": "choice", "values": values, "default": default}),
        }
    }

    fn check(&self, value: &Value) -> Result<(), Failure> {
        let ok = match &self.kind {
            Kind::Number { min, max, .. } => value.as_f64().is_some_and(|n| (*min..=*max).contains(&n)),
            Kind::Choice { values, .. } => value.as_str().is_some_and(|v| values.contains(&v)),
        };
        if ok {
            return Ok(());
        }
        let wanted = match &self.kind {
            Kind::Number { min, max, .. } => format!("a number from {min} to {max}"),
            Kind::Choice { values, .. } => format!("one of {}", values.join(", ")),
        };
        Err(Failure::new(Reason::InvalidOption, format!("{} must be {wanted}", self.name)))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Voice {
    /// What the service calls it.
    pub id: String,
    /// What a person reads.
    pub name: String,
    /// The language codes it speaks.
    pub languages: Vec<String>,
    /// The ones it is at its best in: for these it is listed before the other voices.
    pub native: Vec<String>,
    pub settings: Vec<Setting>,
}

impl Voice {
    /// Every option given is one this voice takes, with a value it takes.
    pub fn check(&self, options: &Map<String, Value>) -> Result<(), Failure> {
        for (name, value) in options {
            let Some(setting) = self.settings.iter().find(|s| s.name == name) else {
                return Err(Failure::new(Reason::InvalidOption, format!("{} has no option {name}", self.name)));
            };
            setting.check(value)?;
        }
        Ok(())
    }

    fn describe(&self, default: bool) -> Value {
        let options: Vec<Value> = self.settings.iter().map(Setting::describe).collect();
        json!({"id": self.id, "name": self.name, "default": default, "options": options})
    }
}

/// What a service offers.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Catalog {
    /// In the order of preference.
    pub voices: Vec<Voice>,
}

impl Catalog {
    /// The language codes some voice speaks, sorted.
    pub fn languages(&self) -> Vec<&str> {
        let mut all: Vec<&str> = self.voices.iter().flat_map(|v| v.languages.iter().map(String::as_str)).collect();
        all.sort_unstable();
        all.dedup();
        all
    }

    /// The voices that speak `language`, the default one first.
    pub fn voices_for(&self, language: &str) -> Result<Vec<&Voice>, Failure> {
        let has = |codes: &[String]| codes.iter().any(|code| code == language);
        let mut voices: Vec<&Voice> = self.voices.iter().filter(|v| has(&v.languages)).collect();
        if voices.is_empty() {
            return Err(Failure::new(Reason::UnsupportedLanguage, format!("no voice speaks {language}")));
        }
        voices.sort_by_key(|v| !has(&v.native));
        Ok(voices)
    }

    /// The voice list as the contract has it, cut to `limit` bytes of JSON.
    pub fn list(&self, language: &str, limit: usize) -> Result<Value, Failure> {
        let mut size = 0;
        let mut listed = Vec::new();
        let voices = self.voices_for(language)?;
        for (index, voice) in voices.iter().enumerate() {
            let entry = voice.describe(index == 0);
            size += entry.to_string().len() + 1;
            if size > limit {
                return Ok(json!({"ok": true, "voices": listed, "more": true}));
            }
            listed.push(entry);
        }
        Ok(json!({"ok": true, "voices": listed}))
    }
}

/// One text to speak, checked against its voice.
pub struct Speech<'a> {
    pub language: &'a str,
    pub text: &'a str,
    pub voice: &'a Voice,
    pub options: &'a Map<String, Value>,
}

impl Speech<'_> {
    /// A number option, or its default.
    pub fn number(&self, name: &str, otherwise: f64) -> f64 {
        self.options.get(name).and_then(Value::as_f64).unwrap_or(otherwise)
    }

    /// A choice option, or its default.
    pub fn choice<'b>(&'b self, name: &str, otherwise: &'b str) -> &'b str {
        self.options.get(name).and_then(Value::as_str).unwrap_or(otherwise)
    }
}

pub type Answer<'a, T> = Pin<Box<dyn Future<Output = Result<T, Failure>> + Send + 'a>>;

/// A speech service. The driver bounds every call in time.
pub trait Service: Send + Sync + 'static {
    /// Its name in requests and in `State`.
    fn name(&self) -> &'static str;

    /// Ask the service what it offers. Says `not_set_up` when there is no key or no program.
    fn load(&self) -> Answer<'_, Catalog>;

    /// The spoken text, in any format `sound_codec` takes.
    fn speak<'a>(&'a self, speech: Speech<'a>) -> Answer<'a, Vec<u8>>;
}

/// The language of a tag such as `he-IL` or `en_GB`: `he`, `en`.
pub fn language_of(tag: &str) -> String {
    tag.split(['-', '_']).next().unwrap_or(tag).to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn voice(id: &str, languages: &[&str], native: &[&str]) -> Voice {
        let owned = |codes: &[&str]| codes.iter().map(|c| (*c).to_owned()).collect();
        let settings = vec![Setting::number("speed", 0.5, 2.0, 1.0), Setting::choice("mood", &["calm", "lively"], "calm")];
        Voice { id: id.into(), name: format!("Voice {id}"), languages: owned(languages), native: owned(native), settings }
    }

    #[test]
    fn the_default_voice_is_the_first_native_one() {
        let catalog = Catalog { voices: vec![voice("a", &["en", "he"], &["en"]), voice("b", &["en", "he"], &["he"])] };
        let first = |language| catalog.voices_for(language).unwrap()[0].id.clone();
        assert_eq!((first("en"), first("he")), ("a".into(), "b".into()));
        assert_eq!(catalog.languages(), ["en", "he"]);
        assert_eq!(catalog.voices_for("fr").unwrap_err().reason, Reason::UnsupportedLanguage);
    }

    #[test]
    fn a_list_has_the_contracts_shape() {
        let catalog = Catalog { voices: vec![voice("a", &["he"], &["he"]), voice("b", &["he"], &["he"])] };
        let list = catalog.list("he", 100_000).unwrap();
        assert_eq!(
            list["voices"][0],
            json!({"id": "a", "name": "Voice a", "default": true, "options": [
                {"name": "speed", "kind": "number", "min": 0.5, "max": 2.0, "default": 1.0},
                {"name": "mood", "kind": "choice", "values": ["calm", "lively"], "default": "calm"}]})
        );
        assert_eq!(list["voices"][1]["default"], false);
        assert_eq!(list.get("more"), None);
    }

    #[test]
    fn a_long_list_is_cut_and_says_so() {
        let voices = (0..2000).map(|n| voice(&format!("v{n}"), &["en"], &["en"])).collect();
        let list = Catalog { voices }.list("en", 99_000).unwrap();
        assert!(list.to_string().len() < 100_000, "{} bytes", list.to_string().len());
        assert_eq!(list["more"], true);
        assert_eq!(list["voices"][0]["default"], true);
        assert!(list["voices"].as_array().unwrap().len() > 300);
    }

    #[test]
    fn options_are_checked_against_the_voice() {
        let voice = voice("a", &["he"], &["he"]);
        let check = |options: Value| voice.check(options.as_object().unwrap()).map_err(|f| (f.reason, f.detail));
        assert_eq!(check(json!({"speed": 2, "mood": "lively"})), Ok(()));
        for wrong in [json!({"speed": 2.01}), json!({"speed": "1"}), json!({"mood": "angry"}), json!({"pitch": 1})] {
            assert_eq!(check(wrong.clone()).unwrap_err().0, Reason::InvalidOption, "{wrong}");
        }
        assert_eq!(check(json!({"speed": 9})).unwrap_err().1, "speed must be a number from 0.5 to 2");
    }

    #[test]
    fn a_tag_gives_its_language() {
        assert_eq!(["he-IL", "en_GB", "fr", "EN-gb"].map(language_of), ["he", "en", "fr", "en"]);
    }
}
