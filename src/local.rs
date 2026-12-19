//! The computer's own speech program: `say` on macOS, `espeak-ng` on Linux. It makes a file and
//! plays nothing.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::service::{language_of, Answer, Catalog, Failure, Reason, Service, Setting, Speech, Voice};

/// Both programs speak about this many words a minute unless told otherwise.
const WORDS_PER_MINUTE: f64 = 175.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Program {
    Say,
    Espeak,
}

pub struct Local {
    program: Program,
    path: PathBuf,
}

impl Local {
    /// The program this system has.
    pub fn of_this_system() -> Local {
        if cfg!(target_os = "macos") {
            Local::new(Program::Say, "/usr/bin/say")
        } else {
            Local::new(Program::Espeak, "espeak-ng")
        }
    }

    pub fn new(program: Program, path: impl Into<PathBuf>) -> Local {
        Local { program, path: path.into() }
    }

    /// Run the program with `input` on its standard input; what it printed.
    async fn run(&self, arguments: &[&str], input: &str) -> Result<Vec<u8>, Failure> {
        let mut command = Command::new(&self.path);
        // Dropped at the driver's deadline, the program is killed.
        command.args(arguments).kill_on_drop(true);
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = command.spawn().map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => Failure::new(Reason::NotSetUp, format!("{} is not installed", self.path.display())),
            _ => failed(&e.to_string()),
        })?;
        let mut stdin = child.stdin.take().expect("the program's input is piped");
        let text = input.to_owned();
        // Beside the wait: a program that prints before it reads would otherwise block both.
        let feed = async move {
            // WAIT: speech-service
            let _ = stdin.write_all(text.as_bytes()).await;
        };
        // WAIT: speech-service
        let ((), output) = tokio::join!(feed, child.wait_with_output());
        let output = output.map_err(|e| failed(&e.to_string()))?;
        if !output.status.success() {
            // Not its message, which could repeat the text.
            return Err(failed(&format!("it ended with {}", output.status)));
        }
        Ok(output.stdout)
    }
}

fn failed(what: &str) -> Failure {
    Failure::new(Reason::ServiceFailed, format!("the local speech program failed: {what}"))
}

fn voice(id: &str, name: String, tag: &str) -> Voice {
    let language = language_of(tag);
    let settings = vec![Setting::number("speed", 0.5, 2.0, 1.0)];
    Voice { id: id.to_owned(), name, languages: vec![language.clone()], native: vec![language], settings }
}

/// `Carmit (Hebrew (Israel)) he_IL    # …`: a name that may hold spaces, then the language.
fn say_voices(listing: &str) -> Vec<Voice> {
    let mut voices: Vec<Voice> = Vec::new();
    for line in listing.lines() {
        let described = line.split_once(" # ").map_or(line, |(voice, _)| voice).trim();
        let Some((name, tag)) = described.rsplit_once(char::is_whitespace) else { continue };
        let name = name.trim();
        if !voices.iter().any(|v| v.id == name) {
            voices.push(voice(name, format!("{name} ({tag})"), tag));
        }
    }
    // The list is alphabetical and English begins with novelty voices.
    voices.sort_by_key(|v| !v.id.starts_with("Samantha"));
    voices
}

/// ` 5  he   --/M   Hebrew   sem/he`: the language is also what the voice is chosen by.
fn espeak_voices(listing: &str) -> Vec<Voice> {
    let rows = listing.lines().skip(1).map(|line| line.split_whitespace().collect::<Vec<_>>());
    let listed = rows.filter(|row| row.len() >= 4);
    listed.map(|row| voice(row[1], format!("{} ({})", row[3].replace('_', " "), row[1]), row[1])).collect()
}

fn file_failed(e: std::io::Error) -> Failure {
    failed(&format!("no temporary file: {e}"))
}

impl Service for Local {
    fn name(&self) -> &'static str {
        "local"
    }

    fn load(&self) -> Answer<'_, Catalog> {
        Box::pin(async {
            let arguments: &[&str] = if self.program == Program::Say { &["-v", "?"] } else { &["--voices"] };
            // WAIT: speech-service
            let printed = self.run(arguments, "").await?;
            let listing = String::from_utf8_lossy(&printed);
            let voices = if self.program == Program::Say { say_voices(&listing) } else { espeak_voices(&listing) };
            if voices.is_empty() {
                return Err(failed("it listed no voices"));
            }
            Ok(Catalog { voices })
        })
    }

    fn speak<'a>(&'a self, speech: Speech<'a>) -> Answer<'a, Vec<u8>> {
        Box::pin(async move {
            // Neither program writes a correct WAV header to a pipe. The folder goes with `folder`.
            let folder = tempfile::tempdir().map_err(file_failed)?;
            let file = folder.path().join("speech.wav");
            let path = utf8(&file)?;
            let rate = format!("{:.0}", WORDS_PER_MINUTE * speech.number("speed", 1.0));
            let voice = speech.voice.id.as_str();
            let arguments: &[&str] = match self.program {
                Program::Say => &["-v", voice, "-r", &rate, "-f", "-", "-o", path, "--file-format=WAVE", "--data-format=LEI16@44100"],
                Program::Espeak => &["-v", voice, "-s", &rate, "--stdin", "-w", path],
            };
            // WAIT: speech-service
            self.run(arguments, speech.text).await?;
            // WAIT: speech-file
            tokio::fs::read(&file).await.map_err(|_| failed("it wrote no sound"))
        })
    }
}

fn utf8(path: &Path) -> Result<&str, Failure> {
    path.to_str().ok_or_else(|| failed("the temporary folder's name is not text"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_listing_gives_each_voice_once_with_its_whole_name() {
        let listing = "Albert              en_US    # Hello! My name is Albert.\n\
                       Carmit (Hebrew (Israel)) he_IL    # שלום, שמי כרמית.\n\
                       Carmit (Hebrew (Israel)) he_IL    # שלום, שמי כרמית.\n\
                       Samantha            en_US    # Hello! My name is Samantha.\n";
        let catalog = Catalog { voices: say_voices(listing) };
        assert_eq!(catalog.languages(), ["en", "he"]);
        let hebrew = catalog.voices_for("he").unwrap();
        assert_eq!(hebrew.iter().map(|v| v.id.as_str()).collect::<Vec<_>>(), ["Carmit (Hebrew (Israel))"]);
        assert_eq!(catalog.voices_for("en").unwrap()[0].id, "Samantha");
    }

    #[test]
    fn espeaks_listing_is_chosen_by_language() {
        let listing = "Pty Language       Age/Gender VoiceName          File                 Other Languages\n \
                       5  he              --/M      Hebrew             sem/he               \n \
                       2  en-gb           --/M      English_(Great_Britain) gmw/en          (en 2)\n";
        let voices = espeak_voices(listing);
        let shown: Vec<_> = voices.iter().map(|v| (v.id.as_str(), v.name.as_str(), v.languages[0].as_str())).collect();
        assert_eq!(shown, [("he", "Hebrew (he)", "he"), ("en-gb", "English (Great Britain) (en-gb)", "en")]);
    }
}
