//! Where threads live on disk: `<data dir>/threads/<thread id>/events.jsonl`, one JSON object
//! per line, append only, plus `<data dir>/threads/index.json` for the thread list.
//!
//! Crash safety: a line is written with one `write`; the file is synced at run boundaries (see
//! [`needs_sync`]). A last line that did not make it whole is dropped on load (and cut off the
//! file, so the next append starts on a fresh line). The index is only a cache of what the
//! logs say, written by renaming a finished temporary file; a lost or broken index is rebuilt.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::model::*;

#[derive(Debug)]
pub struct StoreError(pub String);

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for StoreError {}

fn io(what: &str, path: &Path, e: std::io::Error) -> StoreError {
    StoreError(format!("Could not {what} {}: {e}", path.display()))
}

#[derive(Clone, Debug)]
pub struct Store {
    root: PathBuf,
}

/// What a log held when it was read.
#[derive(Debug, Default)]
pub struct LoadedLog {
    pub events: Vec<Stored>,
    /// A last line that was cut short and was dropped.
    pub torn_tail: bool,
    /// Lines in the middle that could not be read and were skipped.
    pub corrupt_lines: u32,
    /// Events of a type this build does not know.
    pub unknown_events: u32,
}

#[derive(Serialize, Deserialize, Default)]
struct IndexFile {
    #[serde(default)]
    shell_seq: u64,
    #[serde(default)]
    threads: Vec<ThreadSummary>,
}

/// Events after which the file is synced: the ones a restart must not lose.
pub fn needs_sync(event: &Event) -> bool {
    matches!(
        event,
        Event::ThreadCreated { .. }
            | Event::UserMessage { .. }
            | Event::RunStarted { .. }
            | Event::RunCompleted { .. }
            | Event::RunFailed { .. }
            | Event::RunInterrupted { .. }
            | Event::SessionFailed { .. }
            | Event::ProviderSessionStarted { .. }
            | Event::RuntimeRequestResolved { .. }
            | Event::RolledBack { .. }
            | Event::ThreadDeleted
    )
}

impl Store {
    /// `data_dir` is the Studio data folder; threads go in a `threads` folder inside it.
    pub fn open(data_dir: &Path) -> Result<Store, StoreError> {
        let root = data_dir.join("threads");
        std::fs::create_dir_all(&root).map_err(|e| io("create", &root, e))?;
        Ok(Store { root })
    }

    pub fn thread_dir(&self, id: &str) -> PathBuf {
        self.root.join(id)
    }

    fn log_path(&self, id: &str) -> PathBuf {
        self.thread_dir(id).join("events.jsonl")
    }

    /// Ids of every thread that has a folder.
    pub fn thread_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = std::fs::read_dir(&self.root).into_iter().flatten().flatten().filter(|e| e.path().is_dir()).filter_map(|e| e.file_name().into_string().ok()).collect();
        ids.sort();
        ids
    }

    pub fn load(&self, id: &str) -> Result<LoadedLog, StoreError> {
        let path = self.log_path(id);
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(LoadedLog::default()),
            Err(e) => return Err(io("read", &path, e)),
        };
        let mut log = LoadedLog::default();
        let mut good_len = 0usize;
        let mut at = 0usize;
        while at < bytes.len() {
            let (line, next, complete) = match bytes[at..].iter().position(|b| *b == b'\n') {
                Some(n) => (&bytes[at..at + n], at + n + 1, true),
                None => (&bytes[at..], bytes.len(), false),
            };
            match serde_json::from_slice::<Stored>(line) {
                Ok(s) => {
                    if s.event == Event::Unknown {
                        log.unknown_events += 1;
                    }
                    log.events.push(s);
                    good_len = next;
                    // A whole record with a lost newline: keep it and let the repair below add it.
                }
                Err(_) if !complete || next >= bytes.len() => {
                    log.torn_tail = true;
                    break;
                }
                Err(_) if line.iter().all(u8::is_ascii_whitespace) => good_len = next,
                Err(_) => {
                    log.corrupt_lines += 1;
                    good_len = next;
                }
            }
            at = next;
        }
        if log.torn_tail || (good_len == bytes.len() && bytes.last().is_some_and(|b| *b != b'\n')) {
            // Cut the broken tail off (or finish the last line) so the next append starts clean.
            let file = OpenOptions::new().write(true).open(&path).map_err(|e| io("open", &path, e))?;
            file.set_len(good_len as u64).map_err(|e| io("repair", &path, e))?;
            if good_len > 0 && bytes[good_len - 1] != b'\n' {
                let mut f = OpenOptions::new().append(true).open(&path).map_err(|e| io("open", &path, e))?;
                f.write_all(b"\n").map_err(|e| io("repair", &path, e))?;
            }
        }
        Ok(log)
    }

    /// Opens a thread's log for appending; `next_seq` is one more than the last stored sequence.
    pub fn writer(&self, id: &str, next_seq: Sequence) -> Result<LogWriter, StoreError> {
        let dir = self.thread_dir(id);
        std::fs::create_dir_all(&dir).map_err(|e| io("create", &dir, e))?;
        let path = self.log_path(id);
        let file = OpenOptions::new().create(true).append(true).open(&path).map_err(|e| io("open", &path, e))?;
        Ok(LogWriter { file, path, next_seq })
    }

    pub fn delete(&self, id: &str) {
        let _ = std::fs::remove_dir_all(self.thread_dir(id));
    }

    fn index_path(&self) -> PathBuf {
        self.root.join("index.json")
    }

    /// The shell sequence the index last held (0 when there is no usable index).
    pub fn read_shell_seq(&self) -> u64 {
        std::fs::read(self.index_path()).ok().and_then(|b| serde_json::from_slice::<IndexFile>(&b).ok()).map(|i| i.shell_seq).unwrap_or(0)
    }

    pub fn read_index(&self) -> Vec<ThreadSummary> {
        std::fs::read(self.index_path()).ok().and_then(|b| serde_json::from_slice::<IndexFile>(&b).ok()).map(|i| i.threads).unwrap_or_default()
    }

    fn models_path(&self) -> PathBuf {
        self.root.join("provider-models.json")
    }

    /// The models each provider reported, as cached by an earlier run (empty when there is none).
    pub fn read_models(&self) -> std::collections::BTreeMap<String, super::orchestrator::ProviderModels> {
        std::fs::read(self.models_path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn write_models(&self, models: &std::collections::BTreeMap<String, super::orchestrator::ProviderModels>) -> Result<(), StoreError> {
        let path = self.models_path();
        let tmp = self.root.join("provider-models.json.tmp");
        let body = serde_json::to_vec_pretty(models).map_err(|e| StoreError(e.to_string()))?;
        std::fs::write(&tmp, body).map_err(|e| io("write", &tmp, e))?;
        std::fs::rename(&tmp, &path).map_err(|e| io("replace", &path, e))
    }

    pub fn write_index(&self, shell_seq: u64, threads: &[ThreadSummary]) -> Result<(), StoreError> {
        let path = self.index_path();
        let tmp = self.root.join("index.json.tmp");
        let body = serde_json::to_vec_pretty(&IndexFile { shell_seq, threads: threads.to_vec() }).map_err(|e| StoreError(e.to_string()))?;
        std::fs::write(&tmp, body).map_err(|e| io("write", &tmp, e))?;
        std::fs::rename(&tmp, &path).map_err(|e| io("replace", &path, e))
    }
}

pub struct LogWriter {
    file: File,
    path: PathBuf,
    next_seq: Sequence,
}

impl LogWriter {
    pub fn append(&mut self, event: Event, at: u64, cmd: Option<CommandId>) -> Result<Stored, StoreError> {
        let stored = Stored { seq: self.next_seq, at, cmd, event };
        let mut line = serde_json::to_vec(&stored).map_err(|e| StoreError(e.to_string()))?;
        line.push(b'\n');
        self.file.write_all(&line).map_err(|e| io("write", &self.path, e))?;
        if needs_sync(&stored.event) {
            self.file.sync_data().map_err(|e| io("sync", &self.path, e))?;
        }
        self.next_seq += 1;
        Ok(stored)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pst-store-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn append_then_load_and_torn_tail_is_cut() {
        let dir = temp("torn");
        let store = Store::open(&dir).unwrap();
        let mut w = store.writer("t", 1).unwrap();
        w.append(Event::ModelSet { model: Some("m".into()) }, 1, None).unwrap();
        w.append(Event::Renamed { title: "x".into() }, 2, Some("c".into())).unwrap();
        drop(w);
        let path = store.log_path("t");
        let mut f = OpenOptions::new().append(true).open(&path).unwrap();
        f.write_all(br#"{"seq":3,"at":3,"event":{"type":"ren"#).unwrap();
        drop(f);
        let log = store.load("t").unwrap();
        assert_eq!(log.events.len(), 2);
        assert!(log.torn_tail);
        // The file was repaired: another load is clean and an append lands on its own line.
        let mut w = store.writer("t", 3).unwrap();
        w.append(Event::EffortSet { effort: None }, 4, None).unwrap();
        let log = store.load("t").unwrap();
        assert_eq!(log.events.iter().map(|s| s.seq).collect::<Vec<_>>(), vec![1, 2, 3]);
        assert!(!log.torn_tail);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn index_round_trips_and_a_broken_one_reads_empty() {
        let dir = temp("index");
        let store = Store::open(&dir).unwrap();
        assert_eq!(store.read_shell_seq(), 0);
        store.write_index(7, &[]).unwrap();
        assert_eq!(store.read_shell_seq(), 7);
        std::fs::write(store.index_path(), b"{ not json").unwrap();
        assert_eq!(store.read_shell_seq(), 0);
        assert!(store.read_index().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
