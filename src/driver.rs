//! The bridge's driver. It has no device: the link is always up, each service is a target, and a
//! request runs in a helper of its own so that one slow service holds up nothing else.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mqtt_bridge_kit::{
    CommandCall, CommandClass, CommandReply, CommandSpec, DeviceDriver, DriverInfo, LinkContext, LinkError, LinkHandle, OpError,
    PropertyMap, Reporter, RequestContext, Scope, TargetState, Timing,
};
use serde_json::{json, Value};
use tokio::sync::Semaphore;
use tokio::time::Instant;
use tracing::{debug, info, warn};

use crate::request::Request;
use crate::service::{Catalog, Failure, Reason, Service, Speech, Voice};

/// The lane a spoken text is answered on.
pub const AUDIO: &str = "Audio";
/// The largest sound sent.
const MAX_AUDIO: usize = 4 * 1024 * 1024;
/// The largest voice list, leaving room for the reply's own fields in 100,000 bytes.
const MAX_LIST: usize = 99_000;
/// How long before the caller stops waiting an answer leaves, at the latest.
const MARGIN: Duration = Duration::from_secs(3);
/// The longest a request lives, counted by the kit from its receipt: [`Limits::request`] and the margin.
pub const LIFETIME: Duration = Duration::from_secs(28);
/// How long a request's id is remembered.
const REMEMBERED: Duration = Duration::from_secs(600);

/// The bridge's times, short in tests.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// A request is answered within this; the store stops waiting at 30 s.
    pub request: Duration,
    /// Asking a service what it offers.
    pub load: Duration,
    /// A service that is ready is asked again after this.
    pub keep: Duration,
    /// How often the services that are not ready are asked again.
    pub poll: Duration,
    /// Requests served at once.
    pub at_once: usize,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            request: Duration::from_secs(25),
            load: Duration::from_secs(20),
            keep: Duration::from_secs(6 * 3600),
            poll: Duration::from_secs(60),
            at_once: 10,
        }
    }
}

/// One service, and what is known of it.
struct Slot {
    service: Box<dyn Service>,
    known: Mutex<Known>,
    loading: AtomicBool,
}

#[derive(Default)]
struct Known {
    /// Kept when the service cannot be reached; dropped when it is no longer set up.
    catalog: Option<Arc<Catalog>>,
    /// The last load's failure, if it failed.
    failure: Option<Failure>,
    /// When the last load ended.
    at: Option<Instant>,
    /// Something since then says the load's answer no longer holds.
    overdue: bool,
}

impl Known {
    /// What `State` says. The kit merges reports, so `reason` is always given: null when ready.
    fn state(&self) -> PropertyMap {
        let ready = self.failure.is_none();
        let languages = self.catalog.as_ref().filter(|_| ready).map(|c| c.languages()).unwrap_or_default();
        let reason = self.failure.as_ref().map(|f| f.reason.as_str());
        [("ready".to_owned(), json!(ready)), ("reason".to_owned(), json!(reason)), ("languages".to_owned(), json!(languages))]
            .into_iter()
            .collect()
    }
}

impl Slot {
    fn due(&self, keep: Duration) -> bool {
        // WAIT: speech-state-lock
        let known = self.known.lock().unwrap();
        known.overdue || known.failure.is_some() || known.at.is_none_or(|at| at.elapsed() >= keep)
    }

    fn state(&self) -> Option<TargetState> {
        // WAIT: speech-state-lock
        let known = self.known.lock().unwrap();
        known.at.map(|_| TargetState::new(self.service.name(), known.state()))
    }

    /// Ask the service what it offers, and report it.
    async fn load(&self, limits: Limits, report: &Reporter) -> Result<Arc<Catalog>, Failure> {
        // WAIT: speech-service
        let loaded = match tokio::time::timeout(limits.load, self.service.load()).await {
            Ok(loaded) => loaded.map(Arc::new),
            Err(_) => Err(Failure::new(Reason::Unreachable, "the service did not answer in time")),
        };
        let name = self.service.name();
        let (before, state) = {
            // WAIT: speech-state-lock
            let mut known = self.known.lock().unwrap();
            let before = known.at.map(|_| known.failure.clone());
            match &loaded {
                Ok(catalog) => (known.catalog, known.failure) = (Some(catalog.clone()), None),
                Err(failure) => {
                    if matches!(failure.reason, Reason::NotSetUp | Reason::Unauthorized) {
                        known.catalog = None;
                    }
                    known.failure = Some(failure.clone());
                }
            }
            (known.at, known.overdue) = (Some(Instant::now()), false);
            (before, known.state())
        };
        report.state(name, state, false);
        let now = loaded.as_ref().err().cloned();
        if before.as_ref() != Some(&now) {
            match &now {
                None => info!(service = name, "The speech service is ready"),
                Some(failure) if failure.reason == Reason::NotSetUp => info!(service = name, detail = %failure.detail, "The speech service is not set up"),
                Some(failure) => warn!(kind = "external_failure", service = name, reason = failure.reason.as_str(), detail = %failure.detail, "The speech service is not ready"),
            }
        }
        loaded
    }

    /// The service no longer takes the key: it is due now, and its state follows.
    fn ask_again(&self) {
        // WAIT: speech-state-lock
        let mut known = self.known.lock().unwrap();
        (known.catalog, known.overdue) = (None, true);
    }

    async fn catalog(&self, limits: Limits, report: &Reporter) -> Result<Arc<Catalog>, Failure> {
        // WAIT: speech-state-lock
        let known = self.known.lock().unwrap().catalog.clone();
        match known {
            Some(catalog) => Ok(catalog),
            // WAIT: speech-service
            None => self.load(limits, report).await,
        }
    }

    /// The voice to speak `language` with. One the catalog does not hold may be new: ask once more.
    async fn voice(&self, language: &str, wanted: Option<&str>, limits: Limits, report: &Reporter) -> Result<Voice, Failure> {
        match choose(self.catalog(limits, report).await?.as_ref(), language, wanted) {
            Ok(voice) => Ok(voice),
            // WAIT: speech-service
            Err(_) => choose(self.load(limits, report).await?.as_ref(), language, wanted),
        }
    }

    async fn serve(&self, request: Request, limits: Limits, report: &Reporter) -> Result<Served, Failure> {
        match request {
            Request::Voices { language, .. } => {
                // WAIT: speech-service
                let catalog = self.load(limits, report).await?;
                catalog.list(&language, MAX_LIST).map(Served::Voices)
            }
            Request::Speak { language, text, voice, options, .. } => {
                let voice = self.voice(&language, voice.as_deref(), limits, report).await?;
                voice.check(&options)?;
                let speech = Speech { language: &language, text: &text, voice: &voice, options: &options };
                // WAIT: speech-service
                let audio = match self.service.speak(speech).await {
                    Ok(audio) => audio,
                    Err(failure) => {
                        if matches!(failure.reason, Reason::NotSetUp | Reason::Unauthorized) {
                            self.ask_again();
                        }
                        return Err(failure);
                    }
                };
                // WAIT: speech-convert
                let sound = tokio::task::spawn_blocking(move || sound_codec::convert(&audio)).await;
                match sound {
                    Ok(Ok(sound)) if sound.bytes.len() <= MAX_AUDIO => Ok(Served::Audio(sound.bytes)),
                    Ok(Ok(_)) => Err(Failure::new(Reason::ServiceFailed, "the speech is longer than a message can carry")),
                    Ok(Err(e)) => Err(Failure::new(Reason::ServiceFailed, format!("the service's audio cannot be used: {e}"))),
                    Err(_) => Err(Failure::new(Reason::ServiceFailed, "the service's audio could not be converted")),
                }
            }
        }
    }
}

fn choose(catalog: &Catalog, language: &str, wanted: Option<&str>) -> Result<Voice, Failure> {
    let voices = catalog.voices_for(language)?;
    let found = match wanted {
        None => voices.first(),
        Some(id) => voices.iter().find(|voice| voice.id == id),
    };
    let missing = || Failure::new(Reason::UnsupportedVoice, format!("no voice {} speaks {language}", wanted.unwrap_or("")));
    found.map(|voice| (*voice).clone()).ok_or_else(missing)
}

enum Served {
    Audio(Vec<u8>),
    Voices(Value),
}

fn answer(reply: CommandReply, served: Result<Served, Failure>) {
    match served {
        Ok(Served::Audio(bytes)) => reply.send_raw(AUDIO, "audio/mpeg", bytes),
        Ok(Served::Voices(list)) => reply.send(list),
        Err(failure) => reply.send(json!({"ok": false, "reason": failure.reason.as_str(), "detail": failure.detail})),
    }
}

/// Clears the flag when the load ends, or is cut off.
struct Loading(Arc<Slot>);

impl Drop for Loading {
    fn drop(&mut self) {
        self.0.loading.store(false, Ordering::SeqCst);
    }
}

pub struct SpeechDriver {
    slots: Vec<Arc<Slot>>,
    limits: Limits,
    link: Option<LinkHandle>,
    /// The ids of the last ten minutes.
    seen: HashMap<Vec<u8>, Instant>,
    serving: Arc<Semaphore>,
}

impl SpeechDriver {
    pub fn new(services: Vec<Box<dyn Service>>, limits: Limits) -> SpeechDriver {
        let slot = |service| Arc::new(Slot { service, known: Mutex::default(), loading: AtomicBool::new(false) });
        SpeechDriver {
            slots: services.into_iter().map(slot).collect(),
            limits,
            link: None,
            seen: HashMap::new(),
            serving: Arc::new(Semaphore::new(limits.at_once)),
        }
    }

    /// Whether this id came in the last ten minutes. Notes it.
    fn repeated(&mut self, id: &[u8]) -> bool {
        let now = Instant::now();
        self.seen.retain(|_, at| now.duration_since(*at) < REMEMBERED);
        self.seen.insert(id.to_owned(), now).is_some()
    }

    /// Ask the services that are due, beside whatever else runs.
    fn load_due(&self, link: &LinkHandle) {
        for slot in &self.slots {
            if !slot.due(self.limits.keep) || slot.loading.swap(true, Ordering::SeqCst) {
                continue;
            }
            let (loading, limits, report) = (Loading(slot.clone()), self.limits, link.report().clone());
            link.spawn_transient(async move {
                // WAIT: speech-service
                let _ = loading.0.load(limits, &report).await;
            });
        }
    }
}

impl DeviceDriver for SpeechDriver {
    fn info(&self) -> DriverInfo {
        DriverInfo {
            commands: ["speak", "voices"].map(|name| CommandSpec::new(name, CommandClass::WithReply)).into(),
            timing: Timing { poll: Some(self.limits.poll), ..Timing::default() },
            ..DriverInfo::default()
        }
    }

    async fn connect(&mut self, ctx: &mut LinkContext) -> Result<(), LinkError> {
        self.link = Some(ctx.handle());
        Ok(())
    }

    async fn disconnect(&mut self) {
        self.link = None;
    }

    /// What is known. A service is asked in the background, so one that does not answer delays no
    /// request; its state follows when it does.
    async fn read_state(&mut self, scope: Scope) -> Result<Vec<TargetState>, OpError> {
        if let Some(link) = &self.link {
            self.load_due(link);
        }
        let wanted = |state: &TargetState| match &scope {
            Scope::Target(target) => state.target == *target,
            _ => true,
        };
        Ok(self.slots.iter().filter_map(|slot| slot.state()).filter(wanted).collect())
    }

    async fn apply(&mut self, _: &str, _: &PropertyMap) -> Result<(), OpError> {
        Err(OpError::Unsupported("a speech service has nothing to set".into()))
    }

    async fn configure(&mut self, _: &str, _: Option<&Value>) -> Result<(), OpError> {
        Ok(())
    }

    async fn execute(&mut self, target: Option<&str>, call: &CommandCall) -> Result<Option<Value>, OpError> {
        self.execute_with_context(target, call, &RequestContext::default()).await
    }

    async fn execute_with_context(&mut self, _: Option<&str>, call: &CommandCall, context: &RequestContext) -> Result<Option<Value>, OpError> {
        let Some(link) = self.link.clone() else { return Err(OpError::Rejected("the bridge is stopping".into())) };
        let Some(reply) = link.report().command_reply() else { return Err(OpError::Rejected("the command has no reply".into())) };
        // An answer nobody can match is not worth paying for.
        let Some(id) = reply.correlation().map(<[u8]>::to_owned) else {
            answer(reply, Err(Failure::new(Reason::Malformed, "the request has no correlation data")));
            return Ok(None);
        };
        if self.repeated(&id) {
            info!(command = %call.command, "A repeated request is not served again");
            reply.silence();
            return Ok(None);
        }
        let accepted = Request::parse(call).and_then(|request| {
            let slot = self.slots.iter().find(|slot| slot.service.name() == request.service()).cloned();
            let slot = slot.ok_or_else(|| Failure::new(Reason::Malformed, format!("there is no service {}", request.service())))?;
            let permit = self.serving.clone().try_acquire_owned();
            let permit = permit.map_err(|_| Failure::new(Reason::Busy, "too many requests at once"))?;
            Ok((request, slot, permit))
        });
        let (request, slot, permit) = match accepted {
            Ok(accepted) => accepted,
            Err(failure) => {
                info!(kind = "validation_rejected", command = %call.command, reason = failure.reason.as_str(), "A request was refused");
                answer(reply, Err(failure));
                return Ok(None);
            }
        };
        let (limits, report, command) = (self.limits, link.report().clone(), call.command.clone());
        let expires = context.deadline().and_then(|at| at.checked_sub(MARGIN)).map(Instant::from_std);
        let end = expires.map_or(Instant::now() + limits.request, |at| at.min(Instant::now() + limits.request));
        link.spawn_transient(async move {
            let _permit = permit;
            let started = Instant::now();
            // WAIT: speech-service
            let served = match tokio::time::timeout_at(end, slot.serve(request, limits, &report)).await {
                Ok(served) => served,
                Err(_) => Err(Failure::new(Reason::Unreachable, "the service did not answer in time")),
            };
            let (service, took_ms) = (slot.service.name(), started.elapsed().as_millis() as u64);
            match &served {
                Ok(_) => info!(%command, service, took_ms, "A request was served"),
                Err(failure) => {
                    info!(%command, service, took_ms, reason = failure.reason.as_str(), "A request failed");
                    debug!(detail = %failure.detail, "Why the request failed");
                }
            }
            answer(reply, served);
        });
        Ok(None)
    }
}
