//! An online service's key: read from a file only its owner can read, and never printed.

use std::fmt;
use std::path::{Path, PathBuf};

use crate::service::{Failure, Reason};

#[derive(Clone, PartialEq, Eq)]
pub struct Key(String);

impl Key {
    /// The key in `path`. Read for every use, so a key put there later needs no restart.
    pub async fn read(path: &Path) -> Result<Key, Failure> {
        let path: PathBuf = path.to_owned();
        // WAIT: speech-file
        let read = tokio::task::spawn_blocking(move || read(&path)).await;
        read.unwrap_or_else(|_| Err(not_set_up("the key file could not be read".into())))
    }

    /// The key as a header value the HTTP client does not print either.
    pub fn header(&self) -> Result<reqwest::header::HeaderValue, Failure> {
        let mut value = reqwest::header::HeaderValue::from_str(&self.0)
            .map_err(|_| not_set_up("the key file holds characters a key cannot have".into()))?;
        value.set_sensitive(true);
        Ok(value)
    }

    /// `text` without this key, should a service repeat it.
    pub fn scrub(&self, text: &str) -> String {
        text.replace(&self.0, "[key]")
    }
}

impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Key(hidden)")
    }
}

fn not_set_up(detail: String) -> Failure {
    Failure::new(Reason::NotSetUp, detail)
}

fn read(path: &Path) -> Result<Key, Failure> {
    use std::os::unix::fs::PermissionsExt;
    let shown = path.display();
    let found = std::fs::metadata(path).map_err(|_| not_set_up(format!("there is no key file {shown}")))?;
    if !found.is_file() {
        return Err(not_set_up(format!("{shown} is not a file")));
    }
    if found.permissions().mode() & 0o077 != 0 {
        return Err(not_set_up(format!("others can read the key file {shown}; run chmod 600 on it")));
    }
    let text = std::fs::read_to_string(path).map_err(|_| not_set_up(format!("the key file {shown} cannot be read")))?;
    match text.trim() {
        "" => Err(not_set_up(format!("the key file {shown} is empty"))),
        key => Ok(Key(key.to_owned())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn file(dir: &tempfile::TempDir, content: &str, mode: u32) -> PathBuf {
        let path = dir.path().join("some.key");
        std::fs::write(&path, content).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        path
    }

    #[test]
    fn a_private_file_gives_its_key_and_prints_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let key = read(&file(&dir, "  canary-71\n", 0o600)).unwrap();
        assert_eq!(key, Key("canary-71".into()));
        assert!(!format!("{key:?} {:?}", key.header().unwrap()).contains("canary"));
        assert_eq!(key.scrub("bad key canary-71."), "bad key [key].");
    }

    #[test]
    fn a_file_others_can_read_is_refused() {
        for mode in [0o640, 0o604, 0o644, 0o660] {
            let dir = tempfile::tempdir().unwrap();
            let failure = read(&file(&dir, "canary-71", mode)).unwrap_err();
            assert_eq!(failure.reason, Reason::NotSetUp, "mode {mode:o}");
            assert!(failure.detail.contains("chmod 600") && !failure.detail.contains("canary"), "{}", failure.detail);
        }
    }

    #[test]
    fn a_missing_or_empty_file_is_not_set_up() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read(&dir.path().join("none.key")).unwrap_err().reason, Reason::NotSetUp);
        assert_eq!(read(dir.path()).unwrap_err().reason, Reason::NotSetUp);
        assert_eq!(read(&file(&dir, " \n", 0o600)).unwrap_err().reason, Reason::NotSetUp);
    }
}
