//! The contract (Store, `docs/guides/mqtt-bridge-contract.md`, "The Speech pair") as a store sees it.

mod support;

use std::time::Duration;

use serde_json::{json, Value};
use support::*;

#[tokio::test(flavor = "multi_thread")]
async fn each_service_says_whether_it_is_ready_and_what_it_speaks() {
    let files = Files::new();
    std::fs::remove_file(files.path("elevenlabs.key")).unwrap();
    let rig = Rig::start(quick(), files).await;
    assert_eq!(rig.state("google").unwrap(), json!({"ready": true, "reason": null, "languages": ["en", "he"]}));
    assert_eq!(rig.state("elevenlabs").unwrap(), json!({"ready": false, "reason": "not_set_up", "languages": []}));
    assert_eq!(rig.state("local").unwrap(), json!({"ready": true, "reason": null, "languages": ["en"]}));
    assert_eq!(rig.broker.retained_on(&rig.topic("Status")).unwrap(), "connected");

    // The key arrives: no restart is needed.
    rig.files.put("elevenlabs.key", ELEVENLABS_KEY, 0o600);
    let ready = json!({"ready": true, "reason": null, "languages": ["en", "he"]});
    rig.until("the new key is found", |r| r.state("elevenlabs").unwrap() == ready).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_spoken_text_is_one_stored_sound_on_the_audio_lane() {
    let rig = Rig::start(quick(), Files::new()).await;
    for service in ["google", "elevenlabs", "local"] {
        let language = if service == "local" { "en" } else { "he" };
        let sound = rig.hear(service, speak(service, language)).await;
        let info = sound_codec::read(&sound.payload).unwrap_or_else(|e| panic!("{service}: {e}"));
        assert!((1000..1100).contains(&info.length_ms), "{service}: {} ms", info.length_ms);
        assert_eq!(sound.properties.as_ref().and_then(|p| p.content_type.as_deref()), Some("audio/mpeg"));
        assert!(!sound.retain, "{service}: the sound was retained");
        assert_eq!(rig.audio(service).len(), 1, "{service} was answered more than once");
    }
    // The text goes to the program on its input, never among its arguments.
    assert_eq!(rig.files.read("input"), "הדלת פתוחה");
    assert!(!rig.files.read("arguments").contains("הדלת"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_becomes_what_each_service_expects() {
    let rig = Rig::start(quick(), Files::new()).await;
    let with = |service: &str, voice: &str, options: Value| {
        let mut command = speak(service, "he");
        command["voice"] = voice.into();
        command["options"] = options;
        command
    };
    rig.hear("plain", speak("google", "he")).await;
    rig.hear("chosen", with("google", "he-IL-Standard-A", json!({"speed": 0.9, "pitch": -2}))).await;
    let asked = rig.web.asked("/v1/text:synthesize");
    assert_eq!(asked[0].header("x-goog-api-key"), Some(GOOGLE_KEY));
    assert_eq!(
        asked[0].body,
        json!({"input": {"text": "הדלת פתוחה"}, "voice": {"languageCode": "he-IL", "name": "he-IL-Chirp3-HD-Kore"},
               "audioConfig": {"audioEncoding": "LINEAR16", "speakingRate": 1.0}})
    );
    assert_eq!(asked[1].body["voice"]["name"], "he-IL-Standard-A");
    assert_eq!(asked[1].body["audioConfig"], json!({"audioEncoding": "LINEAR16", "speakingRate": 0.9, "pitch": -2.0}));

    rig.hear("eleven", with("elevenlabs", "englishone", json!({"stability": "robust", "speed": 1.1}))).await;
    let asked = rig.web.asked("/v1/text-to-speech/englishone?output_format=mp3_44100_96").remove(0);
    assert_eq!(asked.header("xi-api-key"), Some(ELEVENLABS_KEY));
    assert_eq!(asked.body["model_id"], "eleven_v3");
    assert_eq!(asked.body["language_code"], "he");
    assert_eq!(asked.body["voice_settings"], json!({"stability": 1.0, "similarity_boost": 0.75, "speed": 1.1}));

    let mut fast = speak("local", "en");
    fast["options"] = json!({"speed": 2});
    rig.hear("local", fast).await;
    assert!(rig.files.read("arguments").starts_with("-v\nSamantha\n-r\n350\n"), "{}", rig.files.read("arguments"));
}

#[tokio::test(flavor = "multi_thread")]
async fn voices_are_listed_with_the_default_first() {
    let rig = Rig::start(quick(), Files::new()).await;
    let voices = |service: &str, language: &str| json!({"command": "voices", "service": service, "language": language});
    let ids = |answer: &Value| -> Vec<String> {
        let list = answer["voices"].as_array().unwrap();
        assert_eq!(list.iter().map(|v| v["default"] == true).collect::<Vec<_>>(), (0..list.len()).map(|n| n == 0).collect::<Vec<_>>());
        list.iter().map(|v| v["id"].as_str().unwrap().to_owned()).collect()
    };
    let google = rig.ask("1", voices("google", "he")).await;
    assert_eq!((&google["kind"], &google["command"], &google["ok"]), (&json!("reply"), &json!("voices"), &json!(true)));
    assert_eq!(ids(&google), ["he-IL-Chirp3-HD-Kore", "he-IL-Standard-A"], "the bare name needs a model and is left out");
    assert_eq!(google["voices"][0]["name"], "Kore (he-IL, Chirp3-HD)");
    assert_eq!(google["voices"][0]["options"][0]["name"], "speed");
    assert_eq!(ids(&rig.ask("2", voices("google", "en")).await), ["en-US-Chirp3-HD-Kore", "en-AU-Chirp3-HD-Kore"]);
    assert_eq!(ids(&rig.ask("3", voices("elevenlabs", "he")).await), ["hebrewone", "englishone"], "both pages, the native voice first");
    assert_eq!(rig.ask("4", voices("local", "he")).await["reason"], "unsupported_language");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_that_cannot_be_served_says_why_and_costs_nothing() {
    let rig = Rig::start(quick(), Files::new()).await;
    let change = |name: &str, value: Value| {
        let mut command = speak("google", "he");
        command[name] = value;
        command
    };
    let cases = [
        ("language", json!("fr"), "unsupported_language"),
        ("voice", json!("en-US-Chirp3-HD-Kore"), "unsupported_voice"),
        ("options", json!({"speed": 5}), "invalid_option"),
        ("options", json!({"pitch": 1}), "invalid_option"),
        ("text", json!("ש".repeat(1001)), "text_too_long"),
        ("text", json!(" "), "malformed"),
        ("service", json!("nobody"), "malformed"),
    ];
    for (number, (name, value, reason)) in cases.into_iter().enumerate() {
        let answer = rig.ask(&format!("case {number}"), change(name, value)).await;
        assert_eq!((&answer["ok"], &answer["reason"]), (&json!(false), &json!(reason)), "{name}: {answer}");
        assert!(!answer["detail"].as_str().unwrap().is_empty());
    }
    assert!(rig.web.asked("/v1/text:").is_empty(), "a refused request reached the service");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_services_refusal_becomes_the_contracts_reason() {
    let rig = Rig::start(quick(), Files::new()).await;
    let google = |status: u16, message: &str| json!({"error": {"code": status, "message": message}});
    let bad_key = json!({"error": {"code": 400, "message": "API key not valid", "details": [{"reason": "API_KEY_INVALID"}]}});
    let eleven = |status: &str| json!({"detail": {"status": status, "message": format!("about {status}")}});
    let cases = [
        ("google", 400, bad_key, "unauthorized"),
        ("google", 403, google(403, "The API is not enabled"), "unauthorized"),
        ("google", 429, google(429, "Quota exceeded"), "limit_reached"),
        ("google", 500, google(500, &format!("Oops {GOOGLE_KEY}")), "service_failed"),
        ("google", 200, json!({}), "service_failed"),
        ("elevenlabs", 401, eleven("invalid_api_key"), "unauthorized"),
        ("elevenlabs", 401, eleven("quota_exceeded"), "limit_reached"),
        ("elevenlabs", 429, eleven("too_many_concurrent_requests"), "limit_reached"),
        ("elevenlabs", 404, eleven("voice_not_found"), "unsupported_voice"),
        ("elevenlabs", 503, json!(null), "service_failed"),
    ];
    for (number, (service, status, body, reason)) in cases.into_iter().enumerate() {
        rig.web.now(move |asked| if asked.path.contains("/text") { Say::Json(status, body.clone()) } else { well(asked) });
        let answer = rig.ask(&format!("case {number}"), speak(service, "he")).await;
        assert_eq!((&answer["ok"], &answer["reason"]), (&json!(false), &json!(reason)), "{service} {status}: {answer}");
        assert!(!answer.to_string().contains("canary"), "the key was sent to the store: {answer}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_silent_service_ends_at_the_limit_and_holds_up_nothing_else() {
    let limits = mqtt_speech::driver::Limits { request: Duration::from_secs(2), at_once: 2, ..quick() };
    let rig = Rig::start(limits, Files::new()).await;
    rig.web.now(|asked| if asked.path.contains("/text:") { Say::Nothing } else { well(asked) });
    rig.send("first", speak("google", "he"));
    rig.until("the service is asked", |r| r.web.asked("/v1/text:").len() == 1).await;
    // The other services are served meanwhile.
    rig.hear("other", speak("elevenlabs", "he")).await;
    assert!(rig.replies("first").is_empty(), "the other service waited for the silent one");
    rig.send("second", speak("google", "he"));
    rig.until("the second is asked", |r| r.web.asked("/v1/text:").len() == 2).await;
    assert_eq!(rig.ask("third", speak("local", "en")).await["reason"], "busy");
    rig.until("both end", |r| !r.replies("first").is_empty() && !r.replies("second").is_empty()).await;
    assert_eq!(rig.replies("first")[0]["reason"], "unreachable");
    rig.hear("after", speak("local", "en")).await;
}

/// The store stops waiting when the request expires, so the answer must come before that.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_is_answered_before_it_expires() {
    let rig = Rig::start(quick(), Files::new()).await;
    rig.web.now(|asked| if asked.path.contains("/text:") { Say::Nothing } else { well(asked) });
    let sent = std::time::Instant::now();
    rig.send_for(6, "hurried", speak("google", "he"));
    rig.until("it is answered", |r| !r.replies("hurried").is_empty()).await;
    assert!(sent.elapsed() < Duration::from_secs(6), "answered after {:?}", sent.elapsed());
    assert_eq!(rig.replies("hurried")[0]["reason"], "unreachable");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_whose_answer_nobody_can_match_costs_nothing() {
    let rig = Rig::start(quick(), Files::new()).await;
    let options = SendOptions::default().expiry(30).response_topic(&rig.topic("Event"));
    assert!(rig.broker.send_with(&rig.topic("Command"), speak("google", "he").to_string(), &options));
    let refused = |r: &Rig| {
        let events = r.broker.received_on(&r.topic("Event"));
        events.iter().any(|e| e.correlation_data().is_none() && String::from_utf8_lossy(&e.payload).contains("malformed"))
    };
    rig.until("it is refused", refused).await;
    rig.hear("after", speak("google", "he")).await;
    assert_eq!(rig.web.asked("/v1/text:").len(), 1, "the request without an id was paid for");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_key_refused_while_speaking_shows_in_the_state() {
    let rig = Rig::start(quick(), Files::new()).await;
    rig.web.now(|asked| if asked.path.starts_with("/v1/") { Say::Json(403, json!({"error": {"message": "revoked"}})) } else { well(asked) });
    assert_eq!(rig.ask("1", speak("google", "he")).await["reason"], "unauthorized");
    let off = json!({"ready": false, "reason": "unauthorized", "languages": []});
    rig.until("the refusal is reported", |r| r.state("google").unwrap() == off).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_repeated_id_is_not_spoken_again() {
    let rig = Rig::start(quick(), Files::new()).await;
    rig.hear("same", speak("google", "he")).await;
    rig.send("same", speak("google", "he"));
    rig.hear("another", speak("google", "he")).await;
    assert_eq!((rig.audio("same").len(), rig.replies("same").len()), (1, 0));
    assert_eq!(rig.web.asked("/v1/text:").len(), 2, "the repeat was paid for");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_service_that_goes_away_and_returns_is_reported_both_times() {
    let limits = mqtt_speech::driver::Limits { keep: Duration::ZERO, ..quick() };
    let rig = Rig::start(limits, Files::new()).await;
    rig.web.now(|_| Say::Json(403, json!({"error": {"message": "billing is off"}})));
    let off = json!({"ready": false, "reason": "unauthorized", "languages": []});
    rig.until("the refusal is reported", |r| r.state("google").unwrap() == off).await;
    rig.web.now(well);
    let on = json!({"ready": true, "reason": null, "languages": ["en", "he"]});
    rig.until("the recovery is reported", |r| r.state("google").unwrap() == on).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_longest_speech_fits_one_message() {
    let rig = Rig::start(quick(), Files::new()).await;
    // A thousand characters, at the slowest, take about five minutes.
    std::fs::write(rig.files.path("tone.wav"), wav(300.0, 16_000)).unwrap();
    let sound = rig.hear("long", speak("local", "en")).await;
    assert!(sound.payload.len() > 3_500_000, "{} bytes", sound.payload.len());
    assert!(sound_codec::read(&sound.payload).is_ok());
}

#[tokio::test(flavor = "multi_thread")]
async fn no_log_line_or_failure_holds_a_key_or_the_text() {
    let mut rig = Rig::start(quick(), Files::new()).await;
    rig.hear("1", speak("google", "he")).await;
    rig.hear("2", speak("local", "en")).await;
    // A service that quotes what it was sent.
    rig.web.now(|asked| {
        let quote = format!("cannot say {} with {GOOGLE_KEY}", asked.body);
        match asked.path.as_str() {
            path if path.starts_with("/v1/text:") => Say::Json(400, json!({"error": {"status": "INVALID_ARGUMENT", "message": quote}})),
            path if path.starts_with("/v1/text-to") => Say::Json(400, json!({"detail": {"status": "bad_text", "message": quote}})),
            _ => well(asked),
        }
    });
    for (id, service, code) in [("3", "google", "INVALID_ARGUMENT"), ("4", "elevenlabs", "bad_text")] {
        let answer = rig.ask(id, speak(service, "he")).await;
        assert_eq!(answer["detail"], format!("the service answered 400 ({code})"));
    }
    assert!(rig.running.take().unwrap().stop().await);
    // This crate's own lines at every level; the libraries' up to INFO, the level they run at.
    let ours = |r: &support::log::Record| r.level <= tracing::Level::INFO || r.target.starts_with("mqtt_speech");
    let lines: Vec<String> = rig.log.records().iter().filter(|r| ours(r)).map(|r| r.text()).collect();
    assert!(lines.iter().any(|l| l.contains("A request was served")), "the log was not captured: {lines:?}");
    for line in lines {
        assert!(!line.contains("canary") && !line.contains("הדלת"), "{line}");
    }
}
