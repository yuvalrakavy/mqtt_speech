# The wait registry

Every place this bridge waits on something else carries a tag, on its own line above the statement that waits:

```text
// WAIT: speech-service
let reply = http::send(request).await?;
```

The tag names a row here, which says why the wait cannot hang the bridge: **bounded** (it ends within a stated time) or
**acyclic** (nothing it waits on can wait back on it). `tests/wait_registry.rs` checks the tags. After a change, write the
list at the end anew from a checkout of `wait-lint`:

```text
cargo run --manifest-path wait-lint/Cargo.toml -- --root <mqtt_speech> --src src --registry docs/wait-registry.md --write
```

The MQTT side, the signals, the log and the shutdown are the bridge kit's, whose own registry argues them. Each request
and each load of a service's voices runs in a helper of its own, so none of these waits holds up the kit's worker.

## The rows

| Key | Kind | Waits on | Argument |
|---|---|---|---|
| `speech-service` | bounded | an online service's answer, or the local speech program | Every one is inside the request's limit (25 s, or three seconds before the request expires) or the load's (20 s), both set in `driver.rs`. On expiry the work is dropped: an HTTP connection is closed, a program is killed (`kill_on_drop`), and the request is answered `unreachable`. |
| `speech-file` | bounded | the disk: a key file, or the sound the local program wrote | On the blocking threads, inside the same two limits. On expiry the request is answered `unreachable`; a read that never returns holds one blocking thread; the kit's shutdown does not wait for it. |
| `speech-convert` | bounded | converting a sound to the stored format | On a blocking thread, inside the request's limit. On expiry the request is answered `unreachable` and the result is thrown away. It is computation on at most 32 MB and 10 minutes of sound and waits on nothing. |
| `speech-state-lock` | acyclic | what is known of one service (`Slot::known`) | Held for a few assignments: never across an await (`lib.rs` denies clippy's `await_holding_lock`), no other lock taken under it, nothing logged or reported under it. |

## Settings

```wait-lint
wait-methods =
local-methods =
not-waits = sleep, sleep_until, yield_now
```

## Waiters (generated)

```wait-lint-waiters
speech-convert src/driver.rs Slot::serve
speech-file src/key.rs Key::read
speech-file src/local.rs <Local as Service>::speak
speech-service src/driver.rs <SpeechDriver as DeviceDriver>::execute_with_context
speech-service src/driver.rs Slot::catalog
speech-service src/driver.rs Slot::load
speech-service src/driver.rs Slot::serve
speech-service src/driver.rs Slot::voice
speech-service src/driver.rs SpeechDriver::load_due
speech-service src/elevenlabs.rs <ElevenLabs as Service>::load
speech-service src/elevenlabs.rs <ElevenLabs as Service>::speak
speech-service src/elevenlabs.rs ElevenLabs::languages
speech-service src/elevenlabs.rs ElevenLabs::voices
speech-service src/google.rs <Google as Service>::load
speech-service src/google.rs <Google as Service>::speak
speech-service src/http.rs send
speech-service src/local.rs <Local as Service>::load
speech-service src/local.rs <Local as Service>::speak
speech-service src/local.rs Local::run
speech-state-lock src/driver.rs Slot::ask_again
speech-state-lock src/driver.rs Slot::catalog
speech-state-lock src/driver.rs Slot::due
speech-state-lock src/driver.rs Slot::load
speech-state-lock src/driver.rs Slot::state
```
