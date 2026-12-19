//! This computer's own speech program. It writes files and plays nothing. Run it by hand:
//! `cargo nextest run --run-ignored only`.

use mqtt_speech::local::Local;
use mqtt_speech::service::{Service, Speech};

#[tokio::test]
#[ignore = "needs this computer's speech program"]
async fn this_computers_program_speaks() {
    let local = Local::of_this_system();
    let catalog = local.load().await.unwrap();
    let voice = catalog.voices_for("en").unwrap()[0];
    let options = serde_json::Map::new();
    let speech = Speech { language: "en", text: "The door is open", voice, options: &options };
    let sound = sound_codec::convert(&local.speak(speech).await.unwrap()).unwrap();
    println!("{}: {} ms; languages {:?}", voice.name, sound.info.length_ms, catalog.languages());
    assert!((500..4000).contains(&sound.info.length_ms));
}
