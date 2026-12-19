//! The real bridge in-process against a fake broker, a fake web service and a fake speech program,
//! all on this computer. Never the house's broker, never a service that costs money.

#![allow(dead_code)] // each test binary uses its own part

pub mod log;

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mqtt_bridge_kit::{Bridge, Running};
pub use mqtt_test_broker::{FakeBroker, Received, SendOptions};
use mqtt_speech::driver::Limits;
use mqtt_speech::local::{Local, Program};
use mqtt_speech::{elevenlabs, google, service::Service, SpeechDriver};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// The bound on any one wait: a regression fails the test, never hangs the suite.
pub const BOUND: Duration = Duration::from_secs(20);

pub const GOOGLE_KEY: &str = "canary-google-5521";
pub const ELEVENLABS_KEY: &str = "canary-eleven-8734";

/// One request as the web service saw it.
#[derive(Debug, Clone)]
pub struct Asked {
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Value,
}

impl Asked {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

/// What the web service answers: a status and a body, or nothing at all.
pub enum Say {
    Json(u16, Value),
    Bytes(Vec<u8>),
    Nothing,
}

type Script = Arc<Mutex<Box<dyn Fn(&Asked) -> Say + Send>>>;

/// A web service that answers by a script the test can change.
pub struct Web {
    pub url: String,
    script: Script,
    asked: Arc<Mutex<Vec<Asked>>>,
}

/// More connections than any test makes: a loop that reconnects without end is cut off here.
const MAX_CONNECTIONS: usize = 200;

impl Web {
    pub async fn start(script: impl Fn(&Asked) -> Say + Send + 'static) -> Web {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let script: Script = Arc::new(Mutex::new(Box::new(script)));
        let asked = Arc::new(Mutex::new(Vec::new()));
        let (answers, log) = (script.clone(), asked.clone());
        tokio::spawn(async move {
            for _ in 0..MAX_CONNECTIONS {
                let Ok((stream, _)) = listener.accept().await else { return };
                tokio::spawn(serve(stream, answers.clone(), log.clone()));
            }
        });
        Web { url, script, asked }
    }

    pub fn now(&self, script: impl Fn(&Asked) -> Say + Send + 'static) {
        *self.script.lock().unwrap() = Box::new(script);
    }

    pub fn asked(&self, path: &str) -> Vec<Asked> {
        self.asked.lock().unwrap().iter().filter(|a| a.path.starts_with(path)).cloned().collect()
    }
}

async fn serve(mut stream: TcpStream, script: Script, log: Arc<Mutex<Vec<Asked>>>) {
    while let Some(asked) = read(&mut stream).await {
        log.lock().unwrap().push(asked.clone());
        let say = (script.lock().unwrap())(&asked);
        let (status, kind, body) = match say {
            Say::Json(status, body) => (status, "application/json", body.to_string().into_bytes()),
            Say::Bytes(bytes) => (200, "audio/mpeg", bytes),
            Say::Nothing => {
                let _ = stream.read(&mut [0; 1]).await; // until the client gives up
                return;
            }
        };
        let head = format!("HTTP/1.1 {status} Status\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\r\n", body.len());
        if stream.write_all(head.as_bytes()).await.is_err() || stream.write_all(&body).await.is_err() {
            return;
        }
    }
}

async fn read(stream: &mut TcpStream) -> Option<Asked> {
    let mut bytes = Vec::new();
    let mut part = [0; 4096];
    let end = loop {
        if let Some(at) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
            break at;
        }
        match stream.read(&mut part).await {
            Ok(n) if n > 0 => bytes.extend_from_slice(&part[..n]),
            _ => return None,
        }
    };
    let head = String::from_utf8_lossy(&bytes[..end]).into_owned();
    let mut lines = head.lines();
    let path = lines.next()?.split(' ').nth(1)?.to_owned();
    let headers: Vec<(String, String)> =
        lines.filter_map(|l| l.split_once(':')).map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned())).collect();
    let mut asked = Asked { path, headers, body: Value::Null };
    let length: usize = asked.header("content-length").and_then(|l| l.parse().ok()).unwrap_or(0);
    let mut body = bytes[end + 4..].to_vec();
    while body.len() < length {
        match stream.read(&mut part).await {
            Ok(n) if n > 0 => body.extend_from_slice(&part[..n]),
            _ => return None,
        }
    }
    asked.body = serde_json::from_slice(&body).unwrap_or(Value::Null);
    Some(asked)
}

/// A WAV file: a quiet tone, mono, 16 bits.
pub fn wav(seconds: f64, rate: u32) -> Vec<u8> {
    let samples = (seconds * f64::from(rate)) as u32;
    let mut out = Vec::new();
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + samples * 2).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(samples * 2).to_le_bytes());
    for n in 0..samples {
        let angle = f64::from(n) * 440.0 * std::f64::consts::TAU / f64::from(rate);
        out.extend_from_slice(&((angle.sin() * 8000.0) as i16).to_le_bytes());
    }
    out
}

/// Google as it answers when all is well: four voices, and a tone for any text.
pub fn google(asked: &Asked) -> Say {
    use base64::Engine;
    if asked.path.starts_with("/v1/voices") {
        let voice = |name: &str, tag: &str| json!({"name": name, "languageCodes": [tag], "ssmlGender": "FEMALE", "naturalSampleRateHertz": 24000});
        return Say::Json(
            200,
            json!({"voices": [
                voice("en-AU-Chirp3-HD-Kore", "en-AU"),
                voice("en-US-Chirp3-HD-Kore", "en-US"),
                voice("he-IL-Standard-A", "he-IL"),
                voice("he-IL-Chirp3-HD-Kore", "he-IL"),
                voice("Kore", "he-IL"),
            ]}),
        );
    }
    let tone = base64::engine::general_purpose::STANDARD.encode(wav(1.0, 24_000));
    Say::Json(200, json!({"audioContent": tone}))
}

/// ElevenLabs as it answers when all is well: two pages of voices.
pub fn elevenlabs(asked: &Asked) -> Say {
    if asked.path.starts_with("/v1/models") {
        return Say::Json(
            200,
            json!([
                {"model_id": "eleven_old", "languages": [{"language_id": "fr"}]},
                {"model_id": "eleven_v3", "languages": [{"language_id": "en"}, {"language_id": "he"}]},
            ]),
        );
    }
    if asked.path.starts_with("/v2/voices") {
        let voice = |id: &str, language: &str| json!({"voice_id": id, "name": format!("Name of {id}"), "verified_languages": [{"language": language}]});
        return Say::Json(
            200,
            if asked.path.contains("next_page_token=two") {
                json!({"voices": [voice("hebrewone", "he")], "has_more": false, "next_page_token": null})
            } else {
                json!({"voices": [voice("englishone", "en")], "has_more": true, "next_page_token": "two"})
            },
        );
    }
    Say::Bytes(sound_codec::convert(&wav(1.0, 44_100)).unwrap().bytes)
}

/// Keys, and a program that stands in for `say`. It notes its arguments and its input.
pub struct Files {
    pub folder: tempfile::TempDir,
}

impl Files {
    pub fn new() -> Files {
        let files = Files { folder: tempfile::tempdir().unwrap() };
        files.put("google.key", GOOGLE_KEY, 0o600);
        files.put("elevenlabs.key", ELEVENLABS_KEY, 0o600);
        std::fs::write(files.path("tone.wav"), wav(1.0, 22_050)).unwrap();
        let here = files.folder.path().display();
        let program = format!(
            "#!/bin/sh\nif [ \"$2\" = \"?\" ]; then echo 'Samantha  en_US    # Hello'; exit 0; fi\n\
             printf '%s\\n' \"$@\" > {here}/arguments\ncat > {here}/input\n\
             while [ $# -gt 0 ]; do [ \"$1\" = -o ] && cp {here}/tone.wav \"$2\"; shift; done\nexit 0\n"
        );
        files.put("say", &program, 0o700);
        files
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.folder.path().join(name)
    }

    pub fn put(&self, name: &str, content: &str, mode: u32) {
        std::fs::write(self.path(name), content).unwrap();
        std::fs::set_permissions(self.path(name), std::fs::Permissions::from_mode(mode)).unwrap();
    }

    pub fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.path(name)).unwrap()
    }
}

/// Short times, for tests that pass one.
pub fn quick() -> Limits {
    Limits { poll: Duration::from_millis(200), ..Limits::default() }
}

pub struct Rig {
    pub broker: FakeBroker,
    pub web: Web,
    pub files: Files,
    pub log: log::Capture,
    pub running: Option<Running>,
    root: String,
}

impl Rig {
    /// The bridge with all three services, once each has said what it is. The path tells the two
    /// online services apart: only Google has `/v1/voices` and `/v1/text:synthesize`.
    pub async fn start(limits: Limits, files: Files) -> Rig {
        let web = Web::start(well).await;
        Rig::start_on(limits, files, web).await
    }

    pub async fn start_on(limits: Limits, files: Files, web: Web) -> Rig {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = format!("Speech{}x{}", std::process::id(), NEXT.fetch_add(1, Ordering::SeqCst));
        let log = log::Capture::start(&root);
        let broker = FakeBroker::start().await;
        let services: Vec<Box<dyn Service>> = vec![
            Box::new(google::Google::new(&web.url, files.path("google.key"))),
            Box::new(elevenlabs::ElevenLabs::new(&web.url, files.path("elevenlabs.key"), elevenlabs::MODEL)),
            Box::new(Local::new(Program::Say, files.path("say"))),
        ];
        let bridge = Bridge::new("Speech").root(&root).instance("speech").broker(&broker.address());
        let bridge = bridge.request_lifetime_limit(mqtt_speech::driver::LIFETIME);
        let running = bridge.start(SpeechDriver::new(services, limits)).expect("the bridge starts");
        let rig = Rig { broker, web, files, log, running: Some(running), root };
        for service in ["google", "elevenlabs", "local"] {
            rig.until(&format!("{service} is reported"), |r| r.state(service).is_some()).await;
        }
        rig
    }

    pub fn topic(&self, lane: &str) -> String {
        format!("{}/{lane}/speech", self.root)
    }

    pub fn state(&self, service: &str) -> Option<Value> {
        let retained = self.broker.retained_on(&format!("{}/{service}", self.topic("State")))?;
        serde_json::from_slice(&retained).ok()
    }

    pub async fn until(&self, what: &str, mut ready: impl FnMut(&Rig) -> bool) {
        // Polled: what is waited for may be the web service's, of which the broker says nothing.
        let waited = async {
            while !ready(self) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        assert!(tokio::time::timeout(BOUND, waited).await.is_ok(), "waited in vain until {what}");
    }

    /// Publish a command as the store does.
    pub fn send(&self, id: &str, command: Value) {
        self.send_for(30, id, command);
    }

    /// The same, from a caller that waits `seconds`.
    pub fn send_for(&self, seconds: u32, id: &str, command: Value) {
        let options =
            SendOptions::default().expiry(seconds).response_topic(&self.topic("Event")).correlation_data(id.to_owned());
        assert!(self.broker.send_with(&self.topic("Command"), command.to_string(), &options));
    }

    fn on(&self, lane: &str, id: &str) -> Vec<Received> {
        let all = self.broker.received_on(&self.topic(lane));
        all.into_iter().filter(|m| m.correlation_data().is_some_and(|c| c.as_ref() == id.as_bytes())).collect()
    }

    pub fn audio(&self, id: &str) -> Vec<Received> {
        self.on("Audio", id)
    }

    pub fn replies(&self, id: &str) -> Vec<Value> {
        self.on("Event", id).iter().map(|m| serde_json::from_slice(&m.payload).unwrap()).collect()
    }

    /// The JSON answer to one command.
    pub async fn ask(&self, id: &str, command: Value) -> Value {
        self.send(id, command);
        self.until(&format!("{id} is answered"), |r| !r.replies(id).is_empty()).await;
        assert!(self.audio(id).is_empty(), "{id} was answered twice");
        self.replies(id).remove(0)
    }

    /// The sound that answers one command.
    pub async fn hear(&self, id: &str, command: Value) -> Received {
        self.send(id, command);
        self.until(&format!("{id} is answered"), |r| !r.audio(id).is_empty() || !r.replies(id).is_empty()).await;
        assert_eq!(self.replies(id), Vec::<Value>::new(), "{id} failed");
        self.audio(id).remove(0)
    }
}

/// Both online services, well.
pub fn well(asked: &Asked) -> Say {
    if asked.path.starts_with("/v1/voices") || asked.path.starts_with("/v1/text:") {
        google(asked)
    } else {
        elevenlabs(asked)
    }
}

pub fn speak(service: &str, language: &str) -> Value {
    json!({"command": "speak", "service": service, "language": language, "text": "הדלת פתוחה"})
}
