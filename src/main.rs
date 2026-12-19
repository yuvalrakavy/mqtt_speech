//! `mqtt_speech --broker <host[:port]> [--google-key-file <path>] [--elevenlabs-key-file <path>]`
//!
//! The kit owns the command line (`--help` lists it all), the signals, the logging and the exit.

use std::path::PathBuf;
use std::process::ExitCode;

use mqtt_bridge_kit::Bridge;
use mqtt_speech::{driver::{Limits, LIFETIME}, elevenlabs, google, local::Local, SpeechDriver, VERSION};

const GOOGLE_KEY: &str = "google-key-file";
const ELEVENLABS_KEY: &str = "elevenlabs-key-file";
const ELEVENLABS_MODEL: &str = "elevenlabs-model";

fn main() -> ExitCode {
    let bridge = Bridge::new("Speech")
        .app_name("mqtt_speech")
        .version(VERSION)
        .instance("speech")
        .request_lifetime_limit(LIFETIME)
        .option(GOOGLE_KEY, "Google's key, in a file only you can read (~/.config/store-speech/google.key by default)")
        .option(ELEVENLABS_KEY, "ElevenLabs' key, likewise (~/.config/store-speech/elevenlabs.key by default)")
        .option(ELEVENLABS_MODEL, "the ElevenLabs model (eleven_v3 by default)")
        .from_cli();
    if let Some(code) = bridge.usage_exit() {
        return code;
    }
    let key_file = |option: &str, name: &str| match bridge.value(option) {
        Some(path) => PathBuf::from(path),
        None => std::env::home_dir().unwrap_or_default().join(".config/store-speech").join(name),
    };
    let google = google::Google::new(google::URL, key_file(GOOGLE_KEY, "google.key"));
    let model = bridge.value(ELEVENLABS_MODEL).unwrap_or(elevenlabs::MODEL);
    let elevenlabs = elevenlabs::ElevenLabs::new(elevenlabs::URL, key_file(ELEVENLABS_KEY, "elevenlabs.key"), model);
    let services: Vec<Box<dyn mqtt_speech::service::Service>> =
        vec![Box::new(google), Box::new(elevenlabs), Box::new(Local::of_this_system())];
    bridge.run(SpeechDriver::new(services, Limits::default()))
}
