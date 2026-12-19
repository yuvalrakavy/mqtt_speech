//! The speech bridge: text in, a spoken sound out, over MQTT.
//!
//! - `driver`: the bridge kit's `DeviceDriver`: requests, repeats, limits and what is reported;
//! - `request`: what a command asks for;
//! - `service`: what a speech service is, with `google`, `elevenlabs` and `local`;
//! - `http`, `key`: what the two online services share.
//!
//! The text of a request is never logged, and a key is never logged or sent anywhere but to its
//! service.

// A lock held across an await could stop every request at once.
#![deny(clippy::await_holding_lock)]

pub mod driver;
pub mod elevenlabs;
pub mod google;
mod http;
pub mod key;
pub mod local;
pub mod request;
pub mod service;

pub use driver::SpeechDriver;

/// What `Version` says: the kind of bridge, then its version.
pub const VERSION: &str = concat!("mqtt_speech ", env!("CARGO_PKG_VERSION"));
