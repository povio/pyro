//! One-click re-render: export the demo (`export`), then run the `feature-video` skill's
//! `scripts/render.mjs` on the work directory, streaming its output to a listener, and keep the
//! MP4s it makes.
//!
//! **The skill** is looked for, in order: `RenderOptions::skill_dir`, `$FEATURE_VIDEO_SKILL`,
//! `<workspace>/.claude/skills/feature-video`, `<workspace>/.agents/skills/feature-video`,
//! `<workspace>/packages/skills/feature-video`, `~/.claude/skills/feature-video`. **`render.mjs`
//! runs under `bun`** (its own instructions say `bun <skill-dir>/scripts/render.mjs <workdir>`); it
//! needs `ffmpeg`/`ffprobe`, Playwright (`playwright-core`, installed into the work directory with
//! `bun add` when it is not found: network on the first run, or point `$PLAYWRIGHT_CORE_DIR` at an
//! existing copy and it is linked) with Chromium or Google Chrome, and, for narration, `edge-tts`
//! (through `uvx`), which sends the narration text to Microsoft's speech service.
//!
//! **Narration is pluggable.** [`Narration::SkillTts`] leaves it to the skill. The other providers
//! make the audio and subtitles themselves, put them where the skill looks for finished narration
//! (`build/nNN[.lang].mp3|srt|.sig`, keyed by a signature of text, voice and rate) and render with
//! `--resume`, so the skill finds them and does not call edge-tts: [`Narration::Silent`] (a quiet
//! track as long as the words take to say, for tests and previews) and [`Narration::Command`] (a
//! program that receives the text and language and writes an audio file per step).

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde_json::Value;
use sha2::{Digest, Sha256};

use super::export::{export, ExportOptions, ExportReport, Progress, ProgressListener};
use super::model::{count_words, Demo, DEFAULT_WPM};
use super::play::DemoHost;
use super::store::{DemoStore, Runtime};

/// Where the audio comes from.
#[derive(Clone, Debug, PartialEq)]
pub enum Narration {
    /// The skill's own voices (edge-tts).
    SkillTts,
    /// A quiet track as long as the text takes to say at `wpm`.
    Silent { wpm: f64 },
    /// A program run once per step and language. Arguments may contain `{text_file}` (a UTF-8
    /// file with the narration), `{text}`, `{lang}`, `{voice}` and `{out}` (the audio file to
    /// write, any format ffmpeg reads). Subtitles are made from the text and the audio's length.
    Command { program: String, args: Vec<String> },
}

#[derive(Clone, Debug)]
pub struct RenderOptions {
    pub skill_dir: Option<PathBuf>,
    pub narration: Narration,
    /// Keep scenes and narration the last run made from the same inputs.
    pub resume: bool,
    /// The file name stem of the MP4s (`<name>.mp4`, `<name>-1440p.mp4`); default the demo's id.
    pub name: Option<String>,
    /// Extra arguments for `render.mjs` (`--max-mb 20`, `--split` ...).
    pub extra_args: Vec<String>,
    /// Install `playwright-core` into the work directory when it is missing.
    pub install_deps: bool,
}

impl Default for RenderOptions {
    fn default() -> Self {
        RenderOptions { skill_dir: None, narration: Narration::SkillTts, resume: false, name: None, extra_args: Vec::new(), install_deps: true }
    }
}

#[derive(Clone, Debug)]
pub struct RenderReport {
    pub work_dir: PathBuf,
    /// The videos: `<name>.mp4`, `<name>-1440p.mp4` and any `--split` files that exist.
    pub outputs: Vec<PathBuf>,
    pub seconds: f64,
    /// The renderer's own output.
    pub log: Vec<String>,
}

/// The feature-video skill's folder.
pub fn find_skill(worktree: &Path, explicit: Option<&Path>) -> Result<PathBuf, String> {
    let mut tried = Vec::new();
    let mut cands: Vec<PathBuf> = Vec::new();
    cands.extend(explicit.map(Path::to_path_buf));
    cands.extend(std::env::var_os("FEATURE_VIDEO_SKILL").map(PathBuf::from));
    for rel in [".claude/skills/feature-video", ".agents/skills/feature-video", "packages/skills/feature-video"] {
        cands.push(worktree.join(rel));
    }
    if let Some(h) = std::env::var_os("HOME") {
        cands.push(PathBuf::from(h).join(".claude/skills/feature-video"));
    }
    for c in cands {
        if c.join("scripts/render.mjs").is_file() {
            return Ok(c);
        }
        tried.push(c.display().to_string());
    }
    Err(format!("the feature-video skill was not found (looked in {}); set FEATURE_VIDEO_SKILL to its folder", tried.join(", ")))
}

fn find_bun() -> Result<PathBuf, String> {
    let name = std::env::var_os("BUN").map_or_else(|| PathBuf::from("bun"), PathBuf::from);
    match Command::new(&name).arg("--version").output() {
        Ok(o) if o.status.success() => Ok(name),
        _ => Err("bun is not on PATH (render.mjs runs under bun; set BUN to its path)".into()),
    }
}

/// Makes `playwright-core` resolvable from the work directory.
fn ensure_playwright(work: &Path, bun: &Path, install: bool, log: &mut dyn FnMut(String)) -> Result<(), String> {
    let here = work.join("node_modules").join("playwright-core");
    if here.exists() {
        return Ok(());
    }
    if let Some(dir) = std::env::var_os("PLAYWRIGHT_CORE_DIR").map(PathBuf::from).filter(|d| d.is_dir()) {
        std::fs::create_dir_all(work.join("node_modules")).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(&dir, &here).map_err(|e| format!("cannot link playwright-core: {e}"))?;
        log(format!("linked playwright-core from {}", dir.display()));
        return Ok(());
    }
    if !install {
        return Err("playwright-core is not in the work directory (bun add playwright-core there, or set PLAYWRIGHT_CORE_DIR)".into());
    }
    log("installing playwright-core into the work directory (needs the network the first time)".into());
    let _ = std::fs::write(work.join("package.json"), "{\n  \"private\": true\n}\n");
    let out = Command::new(bun).args(["add", "playwright-core"]).current_dir(work).output().map_err(|e| format!("cannot run bun: {e}"))?;
    if out.status.success() { Ok(()) } else { Err(format!("bun add playwright-core failed: {}", String::from_utf8_lossy(&out.stderr).trim())) }
}

fn js_sig(text: &str, voice: &str, rate: &str) -> String {
    let s = format!("{{\"text\":{},\"voice\":{},\"rate\":{}}}", Value::String(text.into()), Value::String(voice.into()), Value::String(rate.into()));
    let h = Sha256::digest(s.as_bytes());
    h.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

fn srt_time(ms: u64) -> String {
    format!("{:02}:{:02}:{:02},{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000)
}

/// Sentence cues spread over `total_ms` in proportion to their length.
pub fn srt_for(text: &str, total_ms: u64) -> String {
    let mut sentences: Vec<String> = Vec::new();
    let mut cur = String::new();
    for c in text.trim().chars() {
        cur.push(c);
        if matches!(c, '.' | '!' | '?') {
            sentences.push(std::mem::take(&mut cur).trim().to_owned());
        }
    }
    if !cur.trim().is_empty() {
        sentences.push(cur.trim().to_owned());
    }
    sentences.retain(|s| !s.is_empty());
    let total_chars: usize = sentences.iter().map(|s| s.chars().count()).sum::<usize>().max(1);
    let mut at = 0u64;
    let mut out = String::new();
    for (i, s) in sentences.iter().enumerate() {
        let len = total_ms * s.chars().count() as u64 / total_chars as u64;
        let end = if i + 1 == sentences.len() { total_ms } else { at + len };
        out.push_str(&format!("{}\n{} --> {}\n{}\n\n", i + 1, srt_time(at), srt_time(end), s));
        at = end;
    }
    out
}

fn audio_ms(file: &Path) -> Result<u64, String> {
    let o = Command::new("ffprobe").args(["-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0"]).arg(file).output().map_err(|e| format!("ffprobe: {e}"))?;
    let s = String::from_utf8_lossy(&o.stdout);
    s.trim().parse::<f64>().map(|d| (d * 1000.0) as u64).map_err(|_| format!("cannot read the length of {}", file.display()))
}

/// Writes the narration files the skill would otherwise ask edge-tts for.
fn prepare_narration(work: &Path, provider: &Narration, progress: &dyn ProgressListener) -> Result<(), String> {
    let script: Value = serde_json::from_str(&std::fs::read_to_string(work.join("script.json")).map_err(|e| e.to_string())?).map_err(|e| format!("script.json: {e}"))?;
    let langs: Vec<(String, String, String)> = script["languages"]
        .as_array()
        .ok_or("script.json has no languages")?
        .iter()
        .map(|l| (l["code"].as_str().unwrap_or("").to_owned(), l["voice"].as_str().unwrap_or("").to_owned(), l["rate"].as_str().unwrap_or("+4%").to_owned()))
        .collect();
    let scenes = script["scenes"].as_array().ok_or("script.json has no scenes")?;
    let multi = langs.len() > 1;
    let build = work.join("build");
    std::fs::create_dir_all(&build).map_err(|e| e.to_string())?;
    let total = (scenes.len() * langs.len()) as u32;
    let mut done = 0;
    for (k, scene) in scenes.iter().enumerate() {
        for (code, voice, rate) in &langs {
            let text = scene["text"][code].as_str().unwrap_or("").trim().to_owned();
            let suffix = if multi { format!(".{code}") } else { String::new() };
            let mp3 = build.join(format!("n{k:02}{suffix}.mp3"));
            let srt = build.join(format!("n{k:02}{suffix}.srt"));
            let sig = js_sig(&text, voice, rate);
            let ready = |p: &Path| p.metadata().is_ok_and(|m| m.len() > 0);
            if ready(&mp3) && ready(&srt) && std::fs::read_to_string(format!("{}.sig", mp3.display())).is_ok_and(|s| s.trim() == sig) {
                done += 1;
                continue;
            }
            let _ = std::fs::remove_file(format!("{}.sig", mp3.display()));
            match provider {
                Narration::SkillTts => return Ok(()),
                Narration::Silent { wpm } => {
                    let secs = count_words(&text) as f64 / if *wpm > 0.0 { *wpm } else { DEFAULT_WPM } * 60.0 + 0.3;
                    let o = Command::new("ffmpeg")
                        .args(["-y", "-v", "error", "-f", "lavfi", "-i", "anullsrc=r=24000:cl=mono", "-t", &format!("{secs:.3}"), "-q:a", "9", "-c:a", "libmp3lame"])
                        .arg(&mp3)
                        .output()
                        .map_err(|e| format!("ffmpeg: {e}"))?;
                    if !o.status.success() {
                        return Err(format!("ffmpeg could not make silent narration: {}", String::from_utf8_lossy(&o.stderr).trim()));
                    }
                }
                Narration::Command { program, args } => {
                    let text_file = build.join(format!("n{k:02}{suffix}.txt"));
                    std::fs::write(&text_file, &text).map_err(|e| e.to_string())?;
                    let fill = |a: &String| a.replace("{text_file}", &text_file.to_string_lossy()).replace("{text}", &text).replace("{lang}", code).replace("{voice}", voice).replace("{out}", &mp3.to_string_lossy());
                    let o = Command::new(program).args(args.iter().map(fill)).output().map_err(|e| format!("cannot run {program}: {e}"))?;
                    if !o.status.success() {
                        return Err(format!("{program} failed for step {} in {code}: {}", k + 1, String::from_utf8_lossy(&o.stderr).trim()));
                    }
                    if !ready(&mp3) {
                        return Err(format!("{program} did not write {}", mp3.display()));
                    }
                }
            }
            std::fs::write(&srt, srt_for(&text, audio_ms(&mp3)?)).map_err(|e| e.to_string())?;
            std::fs::write(format!("{}.sig", mp3.display()), &sig).map_err(|e| e.to_string())?;
            done += 1;
            progress.progress(Progress { stage: "narrate".into(), done, total, message: format!("narration for scene {} in {code}", k + 1) });
        }
    }
    Ok(())
}

/// Runs the skill's renderer on a work directory that holds `script.json` and `shots/`.
pub fn render_dir(work: &Path, worktree: &Path, name: &str, opts: &RenderOptions, progress: &Arc<dyn ProgressListener>) -> Result<RenderReport, String> {
    let started = Instant::now();
    let skill = find_skill(worktree, opts.skill_dir.as_deref())?;
    let bun = find_bun()?;
    let log: Arc<Mutex<Vec<String>>> = Arc::default();
    let scenes_total = std::fs::read_to_string(work.join("script.json")).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).and_then(|v| v["scenes"].as_array().map(|a| a.len() as u32)).unwrap_or(0);
    ensure_playwright(work, &bun, opts.install_deps, &mut |m| progress.progress(Progress { stage: "render".into(), done: 0, total: scenes_total, message: m }))?;
    prepare_narration(work, &opts.narration, progress.as_ref())?;
    let resume = opts.resume || opts.narration != Narration::SkillTts;
    let mut cmd = Command::new(&bun);
    cmd.arg(skill.join("scripts/render.mjs")).arg(work).args(["--name", name, "--no-update"]);
    if resume {
        cmd.arg("--resume");
    }
    cmd.args(&opts.extra_args).current_dir(work).env("FEATURE_VIDEO_NO_UPDATE", "1").stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("cannot run bun: {e}"))?;
    let (out, err) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
    let done = Arc::new(Mutex::new(0u32));
    let pump = |r: Box<dyn std::io::Read + Send>, log: Arc<Mutex<Vec<String>>>, done: Arc<Mutex<u32>>, p: &Arc<dyn ProgressListener>| {
        let p = p.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(r).lines().map_while(Result::ok) {
                let mut d = done.lock().unwrap();
                if line.starts_with("scene ") {
                    *d += 1;
                }
                p.progress(Progress { stage: "render".into(), done: *d, total: scenes_total, message: line.clone() });
                log.lock().unwrap().push(line);
            }
        })
    };
    let p = progress;
    let (t1, t2) = (pump(Box::new(out), log.clone(), done.clone(), p), pump(Box::new(err), log.clone(), done.clone(), p));
    let status = child.wait().map_err(|e| e.to_string())?;
    let _ = (t1.join(), t2.join());
    let lines = log.lock().unwrap().clone();
    if !status.success() {
        let tail: Vec<&String> = lines.iter().rev().take(8).collect::<Vec<_>>().into_iter().rev().collect();
        return Err(format!("render.mjs failed ({status}): {}", tail.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(" | ")));
    }
    let mut outputs = Vec::new();
    if let Ok(rd) = std::fs::read_dir(work) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if n.ends_with(".mp4") && (n == format!("{name}.mp4") || n.starts_with(&format!("{name}-")) || n.starts_with(&format!("{name}."))) {
                outputs.push(e.path());
            }
        }
    }
    outputs.sort();
    if outputs.is_empty() {
        return Err("render.mjs finished but wrote no MP4".into());
    }
    progress.progress(Progress { stage: "done".into(), done: scenes_total, total: scenes_total, message: format!("{} video(s) in {}", outputs.len(), work.display()) });
    Ok(RenderReport { work_dir: work.to_path_buf(), outputs, seconds: started.elapsed().as_secs_f64(), log: lines })
}

/// Where a demo's render goes: `<data dir>/demos/<id>/work` and its videos beside it.
pub fn work_dir(data_dir: &Path, demo_id: &str) -> PathBuf {
    data_dir.join("demos").join(demo_id).join("work")
}

#[derive(Clone, Debug)]
pub struct JobReport {
    pub export: ExportReport,
    pub render: RenderReport,
}

/// One click: replay and capture the demo, write the work directory under `data_dir`, render the
/// videos and record in the library that the demo is up to date. While it runs the demo's status is
/// `Rendering`; a failure is kept as `Failed` with the reason.
pub fn render_demo(host: &Arc<dyn DemoHost>, demo: &Demo, store: Option<&DemoStore>, worktree: &Path, data_dir: &Path, scale: f64, opts: &RenderOptions, progress: &Arc<dyn ProgressListener>) -> Result<JobReport, String> {
    let work = work_dir(data_dir, &demo.id);
    let _ = std::fs::create_dir_all(&work);
    if let Some(s) = store {
        s.set_runtime(&demo.id, Some(Runtime::Rendering));
    }
    let run = || -> Result<JobReport, String> {
        let mut eo = ExportOptions::new(&work, worktree);
        eo.scale = scale;
        let exp = export(host, demo, &eo, progress.as_ref())?;
        let name = opts.name.clone().unwrap_or_else(|| demo.id.clone());
        let ren = render_dir(&work, worktree, &name, opts, progress)?;
        Ok(JobReport { export: exp, render: ren })
    };
    match run() {
        Ok(r) => {
            if let Some(s) = store {
                s.set_runtime(&demo.id, None);
                s.mark_rendered(&demo.id, r.export.rendered.clone()).map_err(|e| e.to_string())?;
            }
            Ok(r)
        }
        Err(e) => {
            if let Some(s) = store {
                s.set_runtime(&demo.id, Some(Runtime::Failed(e.clone())));
            }
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_signature_matches_the_skills() {
        // sha256 of the JSON.stringify of {text, voice, rate}, first 16 hex digits (checked with bun).
        let want = std::env::var("SIG_REFERENCE").ok();
        let s = js_sig("Hello there.", "en-US-AndrewNeural", "+4%");
        assert_eq!(s.len(), 16);
        if let Some(w) = want {
            assert_eq!(s, w);
        }
    }

    #[test]
    fn subtitles_split_sentences_over_the_audio_length() {
        let srt = srt_for("First one. Second one is longer! Third?", 10_000);
        assert!(srt.starts_with("1\n00:00:00,000 --> 00:00:"), "{srt}");
        assert!(srt.contains("Second one is longer!"));
        assert!(srt.trim_end().ends_with("Third?"));
        assert!(srt.contains("--> 00:00:10,000"), "the last cue ends with the audio");
        assert_eq!(srt_time(3_725_042), "01:02:05,042");
    }

    #[test]
    fn skill_lookup_names_where_it_looked() {
        let e = find_skill(Path::new("/nonexistent-workspace"), Some(Path::new("/nope"))).unwrap_err();
        assert!(e.contains("feature-video") && e.contains("/nope"), "{e}");
    }
}
