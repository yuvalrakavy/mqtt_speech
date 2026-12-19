# mqtt_speech

An MQTT bridge that turns text into speech. A program publishes a text; the bridge answers with an MP3.

| Service | What it needs |
|---|---|
| `google` | a Google Cloud key with the Text-to-Speech API enabled |
| `elevenlabs` | an ElevenLabs key that may read voices and models and use text to speech |
| `local` | nothing on macOS (`say`); `espeak-ng` on Linux |

Each works without the others. It is part of a home automation system whose object store asks for the speech, and is built
on [`mqtt-bridge-kit`](https://github.com/yuvalrakavy/tracing-init).

## Run it

```bash
cargo build --release
```

```bash
target/release/mqtt_speech --broker localhost
```

`--help` lists every option. There is one bridge per broker and root.

**Keys.** Put each key in a file only you can read. The bridge looks for `~/.config/store-speech/google.key` and
`~/.config/store-speech/elevenlabs.key`; `--google-key-file` and `--elevenlabs-key-file` name others.

```bash
mkdir -p ~/.config/store-speech && touch ~/.config/store-speech/google.key && chmod 600 ~/.config/store-speech/google.key
```

Then paste the key into the file with an editor. The bridge finds it within a minute, without a restart. It refuses a file
that others can read. A key is sent to its own service and nowhere else: not to the log, and not over MQTT.

To start it with the Mac, see [`launchd/com.villarakavy.mqtt-speech.plist`](launchd/com.villarakavy.mqtt-speech.plist).

## What it says over MQTT

The contract is the section "The Speech pair" of the store's MQTT bridge guide. In short, under the root `Speech`:

| Topic | Payload |
|---|---|
| `State/speech/{service}`, retained | `{"ready":true,"reason":null,"languages":["en","he"]}` |
| `Command/speech` | `{"command":"speak","service":"google","language":"he","text":"…","voice":"…","options":{"speed":0.9}}` or `{"command":"voices","service":"google","language":"he"}` |
| `Audio/speech` | the answer to `speak`: an MP3, with the request's correlation data |
| the request's response topic | the answer to `voices`, and every failure: `{"ok":false,"reason":"limit_reached","detail":"…"}` |

- A request is answered within 25 seconds, and three seconds before it expires. At most 10 are served at once; the next is refused with `busy`.
- A request whose correlation data came in the last 10 minutes is a repeat. It is not spoken or answered again.
- The sound is MP3 at 44.1 kHz, as [`sound_codec`](https://github.com/yuvalrakavy/home_crates) makes it, at most 4 MiB.
- The text is never logged, and no failure quotes it.

## Limits

- The services' voices are read again about every six hours, and whenever a voice list is asked for.
- A request that runs out of time no longer counts among the 10, though converting its sound may go on for a moment.
- A Google voice that needs a separate model name is not listed.
- The Mac's `say` obeys commands such as `[[slnc 500]]` inside a text.

## Tests

```bash
cargo nextest run
```

They use a fake broker, a fake web service and a fake speech program on this computer. No test reaches a paid service.
`cargo nextest run --run-ignored only` tries this computer's own speech program; it writes a file and plays nothing.
