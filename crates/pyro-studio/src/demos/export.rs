//! Export a Demo to the `feature-video` skill's work directory: `script.json`, the captures it
//! names under `shots/`, and the logo and sounds it points at.
//!
//! Every step is replayed against the build as it is now (`play::Replayer`), captured by Pyro at
//! device pixels, and its focus resolved (`resolve`). A step with an action gives two scenes with
//! the same `step` label: the page before the action, then after it. The scene's `region` is the
//! union of the focus boxes in device pixels, padded by 16 CSS px; a step without focus is a
//! whole-screen scene. `page` groups steps on one screen (the camera pans instead of zooming out);
//! it defaults to the State, so a screen or profile jump is a new page.
//!
//! What is written for the skill (see its `SKILL.md`, "script.json"):
//! * `shots/<shot>-source.png` the capture, `shots/<shot>-full.jpg` the same as JPEG (needs
//!   `ffmpeg`), `shots/<shot>-zoom.png` the region cropped without resizing;
//! * `script.json` with `title`, `logo`, `languages` (code, voice, label) and `scenes`: cards and
//!   shot scenes with `text` per language, `step: "N · Label"`.
//!
//! The internal notes of the demo and its steps are **not** exported. The output is byte-stable: an
//! unchanged demo on an unchanged build writes the same bytes.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Serialize;

use super::check::phash;
use super::model::{Card, Demo, Rendered, StepFingerprint};
use super::play::{DemoHost, Replayer, FIRST_FRAME};
use super::resolve::{device_box, region_of, CssBox, StepResolution};
use super::store::head_commit;
use crate::review::capture::{decode_png, Image};

/// Where a long job is.
#[derive(Clone, Debug, PartialEq)]
pub struct Progress {
    /// `replay`, `capture`, `write`, `narrate`, `render`, `encode`, `done`.
    pub stage: String,
    pub done: u32,
    pub total: u32,
    pub message: String,
}

pub trait ProgressListener: Send + Sync {
    fn progress(&self, p: Progress);
}

impl<F: Fn(Progress) + Send + Sync> ProgressListener for F {
    fn progress(&self, p: Progress) {
        self(p)
    }
}

pub struct NoProgress;
impl ProgressListener for NoProgress {
    fn progress(&self, _: Progress) {}
}

#[derive(Clone, Debug)]
pub struct ExportOptions {
    /// The work directory: `script.json` and `shots/` go here.
    pub out_dir: PathBuf,
    /// The workspace (the logo and the sounds are files in it).
    pub worktree: PathBuf,
    /// Device pixels per CSS px. The skill wants at least 2; it captures at 3.
    pub scale: f64,
    /// Padding around the focus, CSS px (the skill's default).
    pub pad_css: f64,
    pub first_frame: u32,
}

impl ExportOptions {
    pub fn new(out_dir: &Path, worktree: &Path) -> ExportOptions {
        ExportOptions { out_dir: out_dir.to_path_buf(), worktree: worktree.to_path_buf(), scale: 3.0, pad_css: 16.0, first_frame: FIRST_FRAME }
    }
}

/// One shot scene's inputs to `script.json`.
#[derive(Clone, Debug, PartialEq)]
pub struct ShotScene {
    pub shot: String,
    pub region: [i64; 4],
    pub step_index: usize,
}

/// Files the script refers to (paths relative to the work directory).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Assets {
    pub logo: Option<String>,
    /// Sound id to its path.
    pub sounds: BTreeMap<String, String>,
}

#[derive(Serialize)]
struct LanguageOut {
    code: String,
    voice: String,
    label: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    rate: String,
}

#[derive(Serialize)]
struct CardOut {
    card: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    sub: BTreeMap<String, String>,
    text: BTreeMap<String, String>,
}

#[derive(Serialize)]
struct ShotOut {
    shot: String,
    region: [i64; 4],
    page: String,
    step: String,
    text: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sound: Option<String>,
    #[serde(rename = "soundCaption", skip_serializing_if = "BTreeMap::is_empty")]
    sound_caption: BTreeMap<String, String>,
    #[serde(rename = "soundFirst", skip_serializing_if = "std::ops::Not::not")]
    sound_first: bool,
}

#[derive(Serialize)]
#[serde(untagged)]
enum SceneOut {
    Card(CardOut),
    Shot(ShotOut),
}

#[derive(Serialize)]
struct ScriptOut {
    title: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    logo: Option<String>,
    languages: Vec<LanguageOut>,
    scenes: Vec<SceneOut>,
}

fn card_out(c: &Card, langs: &[String]) -> CardOut {
    let only = |m: &BTreeMap<String, String>| m.iter().filter(|(k, _)| langs.contains(k)).map(|(k, v)| (k.clone(), v.trim().to_owned())).collect::<BTreeMap<_, _>>();
    CardOut { card: only(&c.card), sub: only(&c.sub), text: only(&c.text) }
}

/// The `script.json` text for `demo` and the shots taken (pure: no files, no notes). Languages
/// with no narration for a step are an error (the renderer needs every one).
pub fn script_json(demo: &Demo, shots: &[ShotScene], assets: &Assets) -> Result<String, String> {
    let problems = demo.problems(None);
    if !problems.is_empty() {
        return Err(problems.join("; "));
    }
    let langs: Vec<String> = demo.languages.iter().map(|l| l.code.clone()).collect();
    let mut scenes = Vec::new();
    if let Some(c) = &demo.intro {
        scenes.push(SceneOut::Card(card_out(c, &langs)));
    }
    let mut first_of_step = std::collections::BTreeSet::new();
    for s in shots {
        let step = &demo.steps[s.step_index];
        let sound = step.sound.as_ref().filter(|_| first_of_step.insert(s.step_index)).and_then(|id| demo.sounds.iter().find(|x| &x.id == id));
        scenes.push(SceneOut::Shot(ShotOut {
            shot: s.shot.clone(),
            region: s.region,
            page: demo.page_of(step),
            step: format!("{} · {}", s.step_index + 1, step.label.trim()),
            text: langs.iter().filter_map(|l| step.narration.get(l).map(|t| (l.clone(), t.trim().to_owned()))).collect(),
            sound: sound.and_then(|x| assets.sounds.get(&x.id).cloned()),
            sound_caption: sound.map(|x| x.caption.iter().filter(|(k, _)| langs.contains(k)).map(|(k, v)| (k.clone(), v.clone())).collect()).unwrap_or_default(),
            sound_first: sound.is_some_and(|x| x.first),
        }));
    }
    if let Some(c) = &demo.outro {
        scenes.push(SceneOut::Card(card_out(c, &langs)));
    }
    let out = ScriptOut {
        title: demo.title.iter().filter(|(k, _)| langs.contains(k)).map(|(k, v)| (k.clone(), v.clone())).collect(),
        logo: assets.logo.clone(),
        languages: demo.languages.iter().map(|l| LanguageOut { code: l.code.clone(), voice: l.voice_or_default(), label: l.label_or_default(), rate: l.rate.clone() }).collect(),
        scenes,
    };
    let mut t = serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?;
    t.push('\n');
    Ok(t)
}

/// What one step looked like in the walk.
pub struct StepShots {
    pub index: usize,
    /// The page as the step is entered, when the step has an action.
    pub before: Option<(Image, StepResolution)>,
    /// The page after the action (the page itself without one).
    pub after: (Image, StepResolution),
    pub state_hash: String,
}

/// Replays every step and hands what it looked like to `each`. A step that cannot be shown stops
/// the walk with the reason.
pub fn walk(host: &Arc<dyn DemoHost>, demo: &Arc<Demo>, scale: f64, first_frame: u32, progress: &dyn ProgressListener, each: &mut dyn FnMut(StepShots) -> Result<(), String>) -> Result<(), String> {
    walk_with(host, demo, scale, first_frame, progress, each, None)
}

/// As [`walk`]; with `on_error`, a step that cannot be replayed (its State is gone, its action
/// found nothing) is reported there and the walk goes on with the next step on a fresh page.
pub fn walk_with(
    host: &Arc<dyn DemoHost>,
    demo: &Arc<Demo>,
    scale: f64,
    first_frame: u32,
    progress: &dyn ProgressListener,
    each: &mut dyn FnMut(StepShots) -> Result<(), String>,
    mut on_error: Option<&mut dyn FnMut(usize, String)>,
) -> Result<(), String> {
    let mut rp = Replayer::new(host.clone(), demo.clone(), scale, first_frame);
    let mut failed_before = false;
    let total = demo.steps.len() as u32;
    for (i, step) in demo.steps.iter().enumerate() {
        progress.progress(Progress { stage: "replay".into(), done: i as u32, total, message: format!("step {}: {}", i + 1, step.label) });
        let at = |m: String| format!("step {} ({}): {m}", i + 1, step.label);
        let one = |rp: &mut Replayer, fresh: bool| -> Result<StepShots, String> {
            rp.enter(step, fresh).map_err(&at)?;
            let before = if step.action.is_empty() {
                None
            } else {
                let img = rp.picture().map_err(&at)?.ok_or_else(|| at("this host cannot capture pictures".into()))?;
                Some((img, rp.resolve(step).map_err(&at)?))
            };
            rp.run_action(step, &mut |_, _| {}).map_err(&at)?;
            let img = rp.picture().map_err(&at)?.ok_or_else(|| at("this host cannot capture pictures".into()))?;
            let res = rp.resolve(step).map_err(&at)?;
            let state_hash = host.state_hash(&step.state).unwrap_or_default();
            Ok(StepShots { index: i, before, after: (img, res), state_hash })
        };
        match one(&mut rp, failed_before) {
            Ok(shots) => {
                failed_before = false;
                each(shots).map_err(&at)?;
            }
            Err(m) => match on_error.as_mut() {
                Some(f) => {
                    f(i, m);
                    failed_before = true;
                    rp.close();
                }
                None => return Err(m),
            },
        }
    }
    progress.progress(Progress { stage: "replay".into(), done: total, total, message: "all steps replayed".into() });
    rp.close();
    Ok(())
}

/// Crops `img` to `region` `[left, top, right, bottom]` device pixels.
pub fn crop(img: &Image, region: [i64; 4]) -> Image {
    let (x0, y0) = (region[0].clamp(0, i64::from(img.width)) as u32, region[1].clamp(0, i64::from(img.height)) as u32);
    let (x1, y1) = (region[2].clamp(0, i64::from(img.width)) as u32, region[3].clamp(0, i64::from(img.height)) as u32);
    let (w, h) = (x1.saturating_sub(x0), y1.saturating_sub(y0));
    let mut rgba = Vec::with_capacity(w as usize * h as usize * 4);
    for y in y0..y0 + h {
        let from = (y as usize * img.width as usize + x0 as usize) * 4;
        rgba.extend_from_slice(&img.rgba[from..from + w as usize * 4]);
    }
    Image { width: w, height: h, rgba }
}

pub fn have_ffmpeg() -> bool {
    std::process::Command::new("ffmpeg").arg("-version").output().is_ok_and(|o| o.status.success())
}

fn jpeg_of(source: &Path, jpg: &Path) -> Result<(), String> {
    let out = std::process::Command::new("ffmpeg").args(["-y", "-v", "error", "-i"]).arg(source).args(["-frames:v", "1", "-q:v", "2"]).arg(jpg).output().map_err(|e| format!("ffmpeg: {e}"))?;
    if out.status.success() { Ok(()) } else { Err(format!("ffmpeg could not write {}: {}", jpg.display(), String::from_utf8_lossy(&out.stderr).trim())) }
}

fn write_if_changed(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if std::fs::read(path).is_ok_and(|b| b == bytes) {
        return Ok(());
    }
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p).map_err(|e| format!("cannot create {}: {e}", p.display()))?;
    }
    std::fs::write(path, bytes).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

#[derive(Clone, Debug)]
pub struct ExportReport {
    pub script: PathBuf,
    pub script_text: String,
    pub shots: Vec<String>,
    pub warnings: Vec<String>,
    /// What each step looked like: store it with `DemoStore::mark_rendered` once the video is made.
    pub rendered: Rendered,
}

fn copy_asset(worktree: &Path, rel: &str, out_dir: &Path, to: &str) -> Result<String, String> {
    let from = if Path::new(rel).is_absolute() { PathBuf::from(rel) } else { worktree.join(rel) };
    let bytes = std::fs::read(&from).map_err(|e| format!("cannot read {}: {e}", from.display()))?;
    write_if_changed(&out_dir.join(to), &bytes)?;
    Ok(to.to_owned())
}

/// Replays `demo`, captures it and writes the skill's work directory. See the module docs.
pub fn export(host: &Arc<dyn DemoHost>, demo: &Demo, opts: &ExportOptions, progress: &dyn ProgressListener) -> Result<ExportReport, String> {
    let known = host.states();
    let problems = demo.problems((!known.is_empty()).then_some(&known));
    if !problems.is_empty() {
        return Err(problems.join("; "));
    }
    let demo = Arc::new(demo.clone());
    let mut warnings = Vec::new();
    let ffmpeg = have_ffmpeg();
    if !ffmpeg {
        warnings.push("ffmpeg is not on PATH: the full-screen JPEGs (shots/<shot>-full.jpg) were not written, and the renderer needs both ffmpeg and them".to_owned());
    }
    let shots_dir = opts.out_dir.join("shots");
    std::fs::create_dir_all(&shots_dir).map_err(|e| format!("cannot create {}: {e}", shots_dir.display()))?;
    let mut scenes: Vec<ShotScene> = Vec::new();
    let mut finger: Vec<StepFingerprint> = Vec::new();
    let mut names: Vec<String> = Vec::new();
    let total = demo.steps.len() as u32;
    let mut write_shot = |name: &str, img: &Image, res: &StepResolution, fallback: Option<&StepResolution>, step_index: usize, warnings: &mut Vec<String>| -> Result<(), String> {
        let step = &demo.steps[step_index];
        let eff = f64::from(img.width) / f64::from(demo.size_of(step).width.max(1));
        if eff < 2.0 {
            warnings.push(format!("step {}: captured at {eff:.1} device pixels per CSS pixel; the skill wants at least 2", step_index + 1));
        }
        let mut boxes: Vec<CssBox> = res.boxes_css.clone();
        if boxes.is_empty() {
            if let Some(f) = fallback {
                boxes = f.boxes_css.clone();
            }
        }
        if !step.focus.is_empty() && boxes.len() < step.focus.len() {
            warnings.push(format!("step {}: {} of {} focus targets were not found; the region covers the rest", step_index + 1, step.focus.len() - boxes.len(), step.focus.len()));
        }
        let region = region_of(&boxes, eff, opts.pad_css, img.width, img.height).unwrap_or([0, 0, i64::from(img.width), i64::from(img.height)]);
        let source = shots_dir.join(format!("{name}-source.png"));
        write_if_changed(&source, &img.to_png())?;
        write_if_changed(&shots_dir.join(format!("{name}-zoom.png")), &crop(img, region).to_png())?;
        if ffmpeg {
            let jpg = shots_dir.join(format!("{name}-full.jpg"));
            if !jpg.exists() || std::fs::metadata(&jpg).and_then(|j| std::fs::metadata(&source).map(|s| (j.modified(), s.modified()))).map(|(a, b)| matches!((a, b), (Ok(a), Ok(b)) if a < b)).unwrap_or(true) {
                jpeg_of(&source, &jpg)?;
            }
        }
        scenes.push(ShotScene { shot: name.to_owned(), region, step_index });
        names.push(name.to_owned());
        Ok(())
    };
    let mut done = 0u32;
    let scale = opts.scale;
    walk(host, &demo, scale, opts.first_frame, progress, &mut |s| {
        let step = &demo.steps[s.index];
        let base = if step.id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') && !step.id.is_empty() { step.id.clone() } else { format!("s{}", s.index + 1) };
        if let Some((img, res)) = &s.before {
            write_shot(&format!("{base}-before"), img, res, None, s.index, &mut warnings)?;
        }
        write_shot(&base, &s.after.0, &s.after.1, s.before.as_ref().map(|b| &b.1), s.index, &mut warnings)?;
        let boxes = if s.after.1.boxes_css.is_empty() { s.before.as_ref().map(|b| b.1.boxes_css.clone()).unwrap_or_default() } else { s.after.1.boxes_css.clone() };
        finger.push(StepFingerprint { step: step.id.clone(), state_hash: s.state_hash, boxes, phash: phash(&s.after.0) });
        done += 1;
        progress.progress(Progress { stage: "capture".into(), done, total, message: format!("captured step {}", s.index + 1) });
        Ok(())
    })?;
    // The logo and the sounds.
    let mut assets = Assets::default();
    if !demo.logo.is_empty() {
        let ext = Path::new(&demo.logo).extension().and_then(|e| e.to_str()).unwrap_or("png").to_ascii_lowercase();
        assets.logo = Some(copy_asset(&opts.worktree, &demo.logo, &opts.out_dir, &format!("logo.{ext}"))?);
    }
    for s in &demo.sounds {
        let name = Path::new(&s.file).file_name().and_then(|n| n.to_str()).unwrap_or("sound").to_owned();
        assets.sounds.insert(s.id.clone(), copy_asset(&opts.worktree, &s.file, &opts.out_dir, &format!("sounds/{name}"))?);
    }
    let text = script_json(&demo, &scenes, &assets)?;
    let script = opts.out_dir.join("script.json");
    write_if_changed(&script, text.as_bytes())?;
    progress.progress(Progress { stage: "write".into(), done: total, total, message: format!("wrote {}", script.display()) });
    let eff_scale = demo.steps.first().and_then(|_| scenes.first()).map_or(opts.scale, |_| opts.scale);
    Ok(ExportReport {
        script,
        script_text: text,
        shots: names,
        warnings,
        rendered: Rendered { commit: head_commit(&opts.worktree).unwrap_or_default(), demo_hash: demo.content_hash(), scale: eff_scale, steps: finger },
    })
}

/// Reads a capture the exporter wrote (a PNG), for checks.
pub fn read_png(path: &Path) -> Result<Image, String> {
    decode_png(&std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?)
}

/// The region a [`device_box`] union gives, exposed for callers that crop by hand.
pub fn union_device(boxes: &[CssBox], scale: f64) -> Option<[i64; 4]> {
    let mut it = boxes.iter().map(|b| device_box(*b, scale));
    let first = it.next()?;
    Some(it.fold(first, |u, d| [u[0].min(d[0]), u[1].min(d[1]), u[2].max(d[2]), u[3].max(d[3])]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demos::model::tests::sample;

    #[test]
    fn the_script_is_the_skills_format_without_notes_and_byte_stable() {
        let d = sample();
        let shots = vec![ShotScene { shot: "s1-before".into(), region: [0, 0, 100, 50], step_index: 0 }, ShotScene { shot: "s1".into(), region: [32, 160, 152, 228], step_index: 0 }];
        let a = script_json(&d, &shots, &Assets::default()).unwrap();
        let b = script_json(&d, &shots, &Assets::default()).unwrap();
        assert_eq!(a, b);
        assert!(!a.contains("shortcut"), "notes are not exported");
        let v: serde_json::Value = serde_json::from_str(&a).unwrap();
        assert_eq!(v["languages"][1]["voice"], "sl-SI-PetraNeural");
        assert_eq!(v["scenes"][0]["card"]["sl"], "Dodaj panda");
        assert_eq!(v["scenes"][1]["step"], "1 · Open the dialog");
        assert_eq!(v["scenes"][1]["page"], "home");
        assert_eq!(v["scenes"][2]["region"], serde_json::json!([32, 160, 152, 228]));
        assert_eq!(v["scenes"][2]["text"]["sl"], "Pritisnite Dodaj.");
        if std::env::var_os("BLESS").is_some() {
            std::fs::write(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/golden/demo-script.json"), &a).unwrap();
        }
        let golden = include_str!("../../tests/golden/demo-script.json");
        assert_eq!(a, golden, "regenerate tests/golden/demo-script.json if the format changed on purpose:\n{a}");
    }

    #[test]
    fn missing_narration_is_an_error_not_a_silent_scene() {
        let mut d = sample();
        d.steps[0].narration.remove("sl");
        let e = script_json(&d, &[], &Assets::default()).unwrap_err();
        assert!(e.contains("no narration in sl"), "{e}");
    }

    #[test]
    fn sounds_attach_to_the_first_scene_of_their_step() {
        let mut d = sample();
        d.sounds.push(crate::demos::model::Sound { id: "chime".into(), file: "chime.m4a".into(), caption: BTreeMap::from([("en".into(), "chime".into())]), first: true });
        d.steps[0].sound = Some("chime".into());
        let assets = Assets { logo: Some("logo.svg".into()), sounds: BTreeMap::from([("chime".into(), "sounds/chime.m4a".into())]) };
        let shots = vec![ShotScene { shot: "a".into(), region: [0, 0, 1, 1], step_index: 0 }, ShotScene { shot: "b".into(), region: [0, 0, 1, 1], step_index: 0 }];
        let v: serde_json::Value = serde_json::from_str(&script_json(&d, &shots, &assets).unwrap()).unwrap();
        assert_eq!(v["logo"], "logo.svg");
        assert_eq!(v["scenes"][1]["sound"], "sounds/chime.m4a");
        assert_eq!(v["scenes"][1]["soundFirst"], true);
        assert!(v["scenes"][2].get("sound").is_none());
    }

    #[test]
    fn crop_cuts_the_region_without_resizing() {
        let mut img = Image::filled(10, 8, [0, 0, 0, 255]);
        img.set(3, 2, [9, 9, 9, 255]);
        let c = crop(&img, [3, 2, 6, 5]);
        assert_eq!((c.width, c.height), (3, 3));
        assert_eq!(c.pixel(0, 0), [9, 9, 9, 255]);
        assert_eq!(crop(&img, [8, 6, 99, 99]).width, 2);
    }
}
