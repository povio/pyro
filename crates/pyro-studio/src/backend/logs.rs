//! Logs: one stream shape for the local dev server's output and for remote requests, jobs and
//! deploys; query by time, level and function; a tailer that tells a listener about new lines.
//!
//! The dev server's own output stays in `workspace::devserver` (the app already shows it); this
//! module takes those lines as input (`LogFeed::push_local`) and merges, it never reads the
//! process itself. Remote rows are `GET /v1/projects/:id/logs` and `.../handler-logs?source=job`
//! (verified in `packages/cli/src/logs.ts`: the CLI polls a full page every 2 s and de-duplicates
//! by id, which `Tailer` does too). Nothing in Robodev's API reads logs by time range or level,
//! so those filters run here on what was fetched.

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::api::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Debug,
    Info,
    Warn,
    Error,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LogLine {
    /// Milliseconds since 1970.
    pub at_ms: u64,
    /// `local`, `request`, `job` or `deploy`.
    pub source: String,
    pub level: Level,
    /// The route or job the line belongs to, when known.
    pub function: Option<String>,
    pub status: Option<u16>,
    pub message: String,
    /// The environment name (`local`, `pr-12`, ...).
    pub env: String,
    /// De-duplication key.
    pub id: String,
}

/// `2026-12-12T10:11:12.345Z` -> ms.
pub fn parse_time(s: &str) -> Option<u64> {
    let b = s.as_bytes();
    if b.len() < 19 {
        return None;
    }
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, se) = (n(0..4)?, n(5..7)?, n(8..10)?, n(11..13)?, n(14..16)?, n(17..19)?);
    let ms = if b.len() > 20 && b[19] == b'.' { s[20..].chars().take_while(|c| c.is_ascii_digit()).take(3).collect::<String>().parse::<i64>().ok().map(|v| v * 10i64.pow(3 - s[20..].chars().take_while(|c| c.is_ascii_digit()).take(3).count() as u32)).unwrap_or(0) } else { 0 };
    let (y2, m2) = if mo <= 2 { (y - 1, mo + 9) } else { (y, mo - 3) };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * m2 + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    let t = ((days * 24 + h) * 60 + mi) * 60 + se;
    u64::try_from(t * 1000 + ms).ok()
}

fn level_of_status(s: u16) -> Level {
    match s {
        500..=599 => Level::Error,
        400..=499 => Level::Warn,
        _ => Level::Info,
    }
}

pub fn level_of_text(text: &str) -> Level {
    let l = text.to_lowercase();
    if l.contains("error") || l.contains("fatal") || l.contains("panic") || l.contains("unhandled") {
        Level::Error
    } else if l.contains("warn") {
        Level::Warn
    } else if l.contains("debug") {
        Level::Debug
    } else {
        Level::Info
    }
}

pub fn from_request(env: &str, r: &RequestLogRow) -> Vec<LogLine> {
    let at = parse_time(&r.at).unwrap_or(0);
    let mut msg = format!("{} {} {} {}ms", r.method, r.path, r.status, r.duration_ms.round() as i64);
    if let Some(e) = r.error_message.as_ref().or(r.error.as_ref()) {
        msg.push_str(&format!(" {e}"));
    }
    let mut v = vec![LogLine { at_ms: at, source: "request".into(), level: level_of_status(r.status), function: Some(r.path.clone()), status: Some(r.status), message: msg, env: env.into(), id: format!("req:{}", r.id) }];
    for (i, c) in r.console.iter().enumerate() {
        v.push(LogLine { at_ms: at, source: "request".into(), level: level_of_text(c), function: Some(r.path.clone()), status: None, message: c.clone(), env: env.into(), id: format!("req:{}:{i}", r.id) });
    }
    v
}

pub fn from_job(env: &str, r: &JobLogRow) -> Vec<LogLine> {
    let at = parse_time(&r.at).unwrap_or(0);
    let name = r.job_name.clone().unwrap_or_default();
    let failed = r.job_status.as_deref() == Some("failed");
    let mut v = vec![LogLine {
        at_ms: at,
        source: "job".into(),
        level: if failed { Level::Error } else { Level::Info },
        function: Some(name.clone()),
        status: None,
        message: format!("job {name} {} {}ms", r.job_status.clone().unwrap_or_default(), r.duration_ms.unwrap_or(0.0).round() as i64),
        env: env.into(),
        id: format!("job:{}", r.id),
    }];
    for (i, l) in r.lines.iter().filter(|l| !l.is_empty()).enumerate() {
        v.push(LogLine { at_ms: at, source: "job".into(), level: level_of_text(l), function: Some(name.clone()), status: None, message: l.clone(), env: env.into(), id: format!("job:{}:{i}", r.id) });
    }
    v
}

pub fn from_deploy(env: &str, d: &Deployment) -> Vec<LogLine> {
    let at = parse_time(&d.at).unwrap_or(0);
    let mut v = vec![LogLine {
        at_ms: at,
        source: "deploy".into(),
        level: if d.status == "failed" { Level::Error } else { Level::Info },
        function: None,
        status: None,
        message: format!("deploy {} {}", d.status, d.commit.clone().or(d.branch.clone()).unwrap_or_default()).trim().to_string(),
        env: env.into(),
        id: format!("deploy:{}", d.id),
    }];
    for (i, l) in d.lines.iter().enumerate() {
        v.push(LogLine { at_ms: at, source: "deploy".into(), level: level_of_text(l), function: None, status: None, message: l.clone(), env: env.into(), id: format!("deploy:{}:{i}", d.id) });
    }
    v
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct LogQuery {
    pub since_ms: Option<u64>,
    pub until_ms: Option<u64>,
    pub min_level: Option<Level>,
    /// Substring of the function (route or job name).
    pub function: Option<String>,
    pub text: Option<String>,
    pub source: Option<String>,
    pub limit: Option<usize>,
}

/// Filters and sorts oldest first; with a `limit`, keeps the newest.
pub fn query(lines: &[LogLine], q: &LogQuery) -> Vec<LogLine> {
    let mut v: Vec<LogLine> = lines
        .iter()
        .filter(|l| q.since_ms.map(|s| l.at_ms >= s).unwrap_or(true) && q.until_ms.map(|u| l.at_ms <= u).unwrap_or(true))
        .filter(|l| q.min_level.map(|m| l.level >= m).unwrap_or(true))
        .filter(|l| q.function.as_ref().map(|f| l.function.as_deref().map(|x| x.contains(f.as_str())).unwrap_or(false)).unwrap_or(true))
        .filter(|l| q.text.as_ref().map(|t| l.message.to_lowercase().contains(&t.to_lowercase())).unwrap_or(true))
        .filter(|l| q.source.as_ref().map(|s| &l.source == s).unwrap_or(true))
        .cloned()
        .collect();
    v.sort_by(|a, b| a.at_ms.cmp(&b.at_ms).then(a.id.cmp(&b.id)));
    if let Some(n) = q.limit {
        if v.len() > n {
            v.drain(..v.len() - n);
        }
    }
    v
}

/// Told about new lines on a background thread.
pub trait LogListener: Send + Sync {
    fn lines(&self, env: String, lines: Vec<LogLine>);
}

const KEEP: usize = 2000;

/// What has been seen for one workspace: local lines pushed by the app, remote rows fetched.
#[derive(Default)]
pub struct LogFeed {
    inner: Mutex<(VecDeque<LogLine>, HashSet<String>, u64)>,
}

impl LogFeed {
    /// Adds lines not seen before; returns the new ones.
    pub fn add(&self, lines: Vec<LogLine>) -> Vec<LogLine> {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut fresh = vec![];
        for l in lines {
            if g.1.insert(l.id.clone()) {
                g.0.push_back(l.clone());
                fresh.push(l);
            }
        }
        while g.0.len() > KEEP {
            if let Some(o) = g.0.pop_front() {
                g.1.remove(&o.id);
            }
        }
        fresh
    }

    /// Lines the dev server printed (from `Manager::dev_server_output`); they carry no
    /// timestamp, so they get the time they arrive.
    pub fn push_local(&self, lines: &[String]) -> Vec<LogLine> {
        let now = super::now_ms();
        let seq = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.2 += lines.len() as u64;
            g.2 - lines.len() as u64
        };
        let v = lines
            .iter()
            .enumerate()
            .filter(|(_, l)| !l.trim().is_empty())
            .map(|(i, l)| LogLine { at_ms: now, source: "local".into(), level: level_of_text(l), function: None, status: None, message: l.clone(), env: "local".into(), id: format!("local:{}", seq + i as u64) })
            .collect();
        self.add(v)
    }

    pub fn all(&self) -> Vec<LogLine> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).0.iter().cloned().collect()
    }
}

/// Polls a remote environment every `interval` and tells the listener about rows it has not seen.
/// Dropping the handle (or `stop`) ends the thread.
pub struct Tailer {
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Tailer {
    pub fn start(api: Arc<dyn RobodevApi>, env: EnvironmentView, interval: Duration, feed: Arc<LogFeed>, listener: Arc<dyn LogListener>) -> Tailer {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let handle = std::thread::spawn(move || {
            while !flag.load(Ordering::Relaxed) {
                let mut lines = vec![];
                let mut failed = false;
                match api.request_logs(&env.id, 200, None) {
                    Ok(rows) => rows.iter().for_each(|r| lines.extend(from_request(&env.name, r))),
                    Err(_) => failed = true,
                }
                match api.job_logs(&env.id, 100) {
                    Ok(rows) => rows.iter().for_each(|r| lines.extend(from_job(&env.name, r))),
                    Err(_) => failed = true,
                }
                let mut fresh = feed.add(lines);
                if !fresh.is_empty() {
                    fresh.sort_by(|a, b| a.at_ms.cmp(&b.at_ms));
                    listener.lines(env.name.clone(), fresh);
                }
                // Sleep in small steps so stop is prompt.
                let total = if failed { interval * 3 } else { interval };
                let mut slept = Duration::ZERO;
                while slept < total && !flag.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(20));
                    slept += Duration::from_millis(20);
                }
            }
        });
        Tailer { stop, handle: Some(handle) }
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for Tailer {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times() {
        assert_eq!(parse_time("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_time("2026-12-12T10:11:12.345Z"), Some(1_797_070_272_345));
        assert_eq!(parse_time("2000-03-01T00:00:00.5Z"), Some(951_868_800_500));
        assert_eq!(parse_time("nope"), None);
    }

    #[test]
    fn rows_become_lines_with_levels() {
        let r = RequestLogRow { id: "1".into(), method: "POST".into(), path: "/api/notes".into(), status: 500, duration_ms: 12.4, at: "2026-12-12T10:00:00Z".into(), error_message: Some("boom".into()), console: vec!["warn: slow".into()], ..Default::default() };
        let l = from_request("pr-3", &r);
        assert_eq!(l[0].level, Level::Error);
        assert!(l[0].message.contains("POST /api/notes 500 12ms boom"));
        assert_eq!(l[1].level, Level::Warn);
        assert_eq!(level_of_status(404), Level::Warn);
    }

    #[test]
    fn query_filters_and_merges_local() {
        let feed = LogFeed::default();
        feed.push_local(&["ready on http://localhost:5173".into(), "Error: connect ECONNREFUSED".into(), "".into()]);
        let r = RequestLogRow { id: "9".into(), method: "GET".into(), path: "/api/health".into(), status: 200, at: "2026-12-12T10:00:00Z".into(), ..Default::default() };
        feed.add(from_request("pr-3", &r));
        assert_eq!(feed.add(from_request("pr-3", &r)).len(), 0, "de-duplicated");
        let all = feed.all();
        assert_eq!(all.len(), 3);
        let errs = query(&all, &LogQuery { min_level: Some(Level::Error), ..Default::default() });
        assert_eq!(errs.len(), 1);
        assert_eq!(errs[0].source, "local");
        let health = query(&all, &LogQuery { function: Some("health".into()), ..Default::default() });
        assert_eq!(health.len(), 1);
        let none = query(&all, &LogQuery { since_ms: Some(u64::MAX), ..Default::default() });
        assert!(none.is_empty());
        assert_eq!(query(&all, &LogQuery { limit: Some(1), ..Default::default() }).len(), 1);
    }
}
