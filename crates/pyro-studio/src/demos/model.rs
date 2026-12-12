//! The Demo model (phase 14): an ordered list of steps over States, with focus tags, narration per
//! language, internal notes and what the last render looked like. Pure data (serde JSON), no I/O.
//!
//! ## File format (version 1)
//!
//! One JSON object per Demo at `<worktree>/.pyro-studio/demos/<folder>/<id>.json` (folder
//! optional), fields in the order of [`Demo`], pretty-printed with a final newline, so a change is
//! a reviewable diff and an unchanged demo is byte-identical. Example:
//!
//! ```json
//! {
//!   "version": 1,
//!   "id": "add-a-panda",
//!   "title": { "en": "Add a panda", "sl": "Dodaj panda" },
//!   "description": "How to add an item.",
//!   "languages": [ { "code": "en", "voice": "en-US-AndrewNeural", "label": "English" } ],
//!   "overlay": "none",
//!   "intro": { "card": { "en": "Add a panda" }, "sub": { "en": "Two clicks" }, "text": { "en": "A short tour." } },
//!   "steps": [
//!     {
//!       "id": "s1",
//!       "state": "home",
//!       "focus": [ { "key": "#add", "role": "button", "name": "Add", "tag": "button", "box": [16, 80, 60, 34] } ],
//!       "action": [ { "do": "click", "target": { "role": "button", "name": "Add" } } ],
//!       "label": "Open the dialog",
//!       "narration": { "en": "Press Add to open the dialog." },
//!       "notes": "Mention the shortcut.",
//!       "page": "home"
//!     }
//!   ]
//! }
//! ```
//!
//! * `state`: the State the step shows (jumping to another screen or profile = another State).
//!   `size` (CSS px) overrides the demo's `viewport` for this step.
//! * `action`: States steps (click, fill, type, wait ...) run **from the previous step's page**
//!   when it is the same State and size, else on a fresh frame of `state`. The export captures
//!   before and after it (two scenes, one chapter); a live demo runs it and stops after.
//! * `focus`: see `resolve`; `overlay`: this step's overlay (`none`, `highlight`, `spotlight`),
//!   default the demo's. Videos always use the renderer's close-up and dim.
//! * `notes` are the designer's internal notes (speaker notes in a live demo). They are never exported.
//! * `rendered` is written by an export or render: the commit and what each step looked like.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::states::model::{slug as state_slug, Step};

pub const FORMAT_VERSION: u32 = 1;

/// Words per minute the voices speak at, for estimates (edge-tts a little faster than normal).
pub const DEFAULT_WPM: f64 = 150.0;
/// The renderer's pause between steps, seconds.
pub const STEP_GAP_SECS: f64 = 1.0;
/// A step longer than this is too long for the video (the skill's rule).
pub const LONG_STEP_SECS: f64 = 20.0;

fn version_one() -> u32 {
    FORMAT_VERSION
}

fn is_none_overlay(o: &Overlay) -> bool {
    *o == Overlay::None
}

fn is_blank(s: &str) -> bool {
    s.is_empty()
}

/// What is drawn over a live demo around the focus.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(target_os = "macos", derive(uniffi::Enum))]
pub enum Overlay {
    #[default]
    None,
    /// A frame around the focused element(s).
    Highlight,
    /// The focus lit, the surround dimmed.
    Spotlight,
}

impl Overlay {
    pub fn name(self) -> &'static str {
        match self {
            Overlay::None => "none",
            Overlay::Highlight => "highlight",
            Overlay::Spotlight => "spotlight",
        }
    }
    pub fn parse(s: &str) -> Option<Overlay> {
        [Overlay::None, Overlay::Highlight, Overlay::Spotlight].into_iter().find(|o| o.name() == s)
    }
}

/// A narration language: `voice` is an edge-tts voice (empty: the default of the language).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Language {
    pub code: String,
    #[serde(default, skip_serializing_if = "is_blank")]
    pub voice: String,
    #[serde(default, skip_serializing_if = "is_blank")]
    pub label: String,
    /// edge-tts rate for this voice (`+4%`).
    #[serde(default, skip_serializing_if = "is_blank")]
    pub rate: String,
}

impl Language {
    pub fn new(code: &str) -> Language {
        Language { code: code.into(), ..Language::default() }
    }

    /// The voice to use: the stored one, else a default for common languages.
    pub fn voice_or_default(&self) -> String {
        if !self.voice.is_empty() {
            return self.voice.clone();
        }
        match self.code.split('-').next().unwrap_or("") {
            "en" => "en-US-AndrewNeural",
            "sl" => "sl-SI-PetraNeural",
            "de" => "de-DE-ConradNeural",
            "fr" => "fr-FR-HenriNeural",
            "es" => "es-ES-AlvaroNeural",
            "it" => "it-IT-DiegoNeural",
            "hr" => "hr-HR-SreckoNeural",
            "pt" => "pt-PT-DuarteNeural",
            "nl" => "nl-NL-MaartenNeural",
            _ => "en-US-AndrewNeural",
        }
        .to_owned()
    }

    pub fn label_or_default(&self) -> String {
        if !self.label.is_empty() {
            return self.label.clone();
        }
        match self.code.split('-').next().unwrap_or("") {
            "en" => "English",
            "sl" => "Slovenščina",
            "de" => "Deutsch",
            "fr" => "Français",
            "es" => "Español",
            "it" => "Italiano",
            "hr" => "Hrvatski",
            _ => return self.code.clone(),
        }
        .to_owned()
    }
}

/// An intro or outro card of the video.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Card {
    /// The heading, per language.
    pub card: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub sub: BTreeMap<String, String>,
    /// The narration, per language.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub text: BTreeMap<String, String>,
}

/// A short clip from the product, played in a step.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sound {
    pub id: String,
    /// A file in the workspace (relative to it).
    pub file: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub caption: BTreeMap<String, String>,
    /// Play it before the narration instead of after.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub first: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Size {
    pub width: u32,
    pub height: u32,
}

/// The element a step is about. Stored as tags, not pixel rectangles, so it re-resolves after a
/// redesign: see `resolve`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FocusTarget {
    /// Component source (`src/Panel.tsx:42`), from the inspector, when the build gives one.
    #[serde(default, skip_serializing_if = "is_blank")]
    pub src: String,
    /// A stable CSS key: `[data-pyro-src="..."]`, `[data-testid="..."]` or `#id`.
    #[serde(default, skip_serializing_if = "is_blank")]
    pub key: String,
    /// Accessible-locator fallback: role and name.
    #[serde(default, skip_serializing_if = "is_blank")]
    pub role: String,
    #[serde(default, skip_serializing_if = "is_blank")]
    pub name: String,
    /// The element's own visible text when last seen (fuzzy fallback).
    #[serde(default, skip_serializing_if = "is_blank")]
    pub text: String,
    /// The tag name when last seen.
    #[serde(default, skip_serializing_if = "is_blank")]
    pub tag: String,
    /// Where it was when last seen: `[x, y, width, height]` in CSS px of the viewport.
    #[serde(default, rename = "box", skip_serializing_if = "Option::is_none")]
    pub last_box: Option<[f64; 4]>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DemoStep {
    pub id: String,
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<Size>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub focus: Vec<FocusTarget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overlay: Option<Overlay>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub action: Vec<Step>,
    /// The chapter title (the primary language's).
    pub label: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub narration: BTreeMap<String, String>,
    /// Internal notes: speaker notes in a live demo, never exported.
    #[serde(default, skip_serializing_if = "is_blank")]
    pub notes: String,
    /// Steps on the same screen share a page (the camera pans instead of zooming out). Default: the State.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<String>,
    /// A `Sound::id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sound: Option<String>,
    /// How long autoplay stays here (default: the narration's length).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seconds: Option<f64>,
}

impl DemoStep {
    pub fn new(id: &str, state: &str, label: &str) -> DemoStep {
        DemoStep { id: id.into(), state: state.into(), label: label.into(), ..DemoStep::default() }
    }
}

/// What a step showed at the last render.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StepFingerprint {
    pub step: String,
    /// The State's content hash.
    pub state_hash: String,
    /// The resolved focus boxes, CSS px.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub boxes: Vec<[f64; 4]>,
    /// Perceptual hash (hex) of the capture after the step's action.
    #[serde(default, skip_serializing_if = "is_blank")]
    pub phash: String,
}

/// The last render: when (the commit), of what (a hash of the exportable fields) and how it looked.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rendered {
    pub commit: String,
    pub demo_hash: String,
    pub scale: f64,
    pub steps: Vec<StepFingerprint>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Demo {
    #[serde(default = "version_one")]
    pub version: u32,
    pub id: String,
    pub title: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "is_blank")]
    pub description: String,
    pub languages: Vec<Language>,
    /// The default CSS px size of a step's page.
    pub viewport: Size,
    #[serde(default, skip_serializing_if = "is_none_overlay")]
    pub overlay: Overlay,
    /// A logo for the cards (a workspace file).
    #[serde(default, skip_serializing_if = "is_blank")]
    pub logo: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intro: Option<Card>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outro: Option<Card>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sounds: Vec<Sound>,
    pub steps: Vec<DemoStep>,
    /// Demo-wide internal notes.
    #[serde(default, skip_serializing_if = "is_blank")]
    pub notes: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rendered: Option<Rendered>,
}

impl Demo {
    /// An empty demo in English, 1440 x 900 CSS px (the size the video skill captures at).
    pub fn new(id: &str, title: &str) -> Demo {
        Demo {
            version: FORMAT_VERSION,
            id: id.into(),
            title: BTreeMap::from([("en".to_owned(), title.to_owned())]),
            description: String::new(),
            languages: vec![Language::new("en")],
            viewport: Size { width: 1440, height: 900 },
            overlay: Overlay::None,
            logo: String::new(),
            intro: None,
            outro: None,
            sounds: Vec::new(),
            steps: Vec::new(),
            notes: String::new(),
            rendered: None,
        }
    }

    pub fn primary(&self) -> &str {
        self.languages.first().map_or("en", |l| l.code.as_str())
    }

    pub fn display_title(&self) -> String {
        self.title.get(self.primary()).or_else(|| self.title.values().next()).cloned().unwrap_or_else(|| self.id.clone())
    }

    pub fn step(&self, id: &str) -> Option<&DemoStep> {
        self.steps.iter().find(|s| s.id == id)
    }

    pub fn size_of(&self, step: &DemoStep) -> Size {
        step.size.unwrap_or(self.viewport)
    }

    pub fn overlay_of(&self, step: &DemoStep) -> Overlay {
        step.overlay.unwrap_or(self.overlay)
    }

    /// The page a step belongs to: its own, else its State.
    pub fn page_of(&self, step: &DemoStep) -> String {
        step.page.clone().unwrap_or_else(|| step.state.clone())
    }

    /// A step id not used yet (`s1`, `s2` ...).
    pub fn next_step_id(&self) -> String {
        let mut n = self.steps.len() + 1;
        loop {
            let id = format!("s{n}");
            if self.step(&id).is_none() {
                return id;
            }
            n += 1;
        }
    }

    /// Adds a step at `at` (the end when past it); its id is made unique.
    pub fn add_step(&mut self, mut step: DemoStep, at: Option<usize>) -> String {
        if step.id.is_empty() || self.step(&step.id).is_some() {
            step.id = self.next_step_id();
        }
        let id = step.id.clone();
        let at = at.unwrap_or(self.steps.len()).min(self.steps.len());
        self.steps.insert(at, step);
        id
    }

    pub fn remove_step(&mut self, id: &str) -> bool {
        let n = self.steps.len();
        self.steps.retain(|s| s.id != id);
        self.steps.len() != n
    }

    pub fn move_step(&mut self, id: &str, to: usize) -> bool {
        let Some(from) = self.steps.iter().position(|s| s.id == id) else { return false };
        let s = self.steps.remove(from);
        self.steps.insert(to.min(self.steps.len()), s);
        true
    }

    /// Adds a language (its narrations start empty); false when it is there already.
    pub fn add_language(&mut self, lang: Language) -> bool {
        if self.languages.iter().any(|l| l.code == lang.code) {
            return false;
        }
        self.languages.push(lang);
        true
    }

    /// Removes a language and its narrations, titles and card texts (the primary one cannot go while it is the only one).
    pub fn remove_language(&mut self, code: &str) -> bool {
        if self.languages.len() <= 1 || !self.languages.iter().any(|l| l.code == code) {
            return false;
        }
        self.languages.retain(|l| l.code != code);
        self.title.remove(code);
        for s in &mut self.steps {
            s.narration.remove(code);
        }
        for c in self.intro.iter_mut().chain(self.outro.iter_mut()) {
            c.card.remove(code);
            c.sub.remove(code);
            c.text.remove(code);
        }
        for s in &mut self.sounds {
            s.caption.remove(code);
        }
        true
    }

    /// A hash of everything that makes the video what it is: the demo without notes, the
    /// `rendered` record and the playback-only `seconds`. Equal hashes mean an unchanged video.
    pub fn content_hash(&self) -> String {
        let mut d = self.clone();
        d.notes.clear();
        d.rendered = None;
        for s in &mut d.steps {
            s.notes.clear();
            s.seconds = None;
            s.overlay = None;
        }
        d.overlay = Overlay::None;
        let text = serde_json::to_string(&d).expect("a Demo serializes");
        format!("{:016x}", fnv1a(text.as_bytes()))
    }

    /// Estimated narration length per language, seconds, at `wpm` words a minute.
    pub fn estimate(&self, wpm: f64) -> Vec<LengthEstimate> {
        let wpm = if wpm > 0.0 { wpm } else { DEFAULT_WPM };
        self.languages
            .iter()
            .map(|l| {
                let mut words = 0;
                let mut seconds = 0.0;
                let mut long = Vec::new();
                for t in self.intro.iter().chain(self.outro.iter()) {
                    let w = t.text.get(&l.code).map_or(0, |t| count_words(t));
                    words += w;
                    seconds += (w as f64 / wpm * 60.0).max(3.0) + STEP_GAP_SECS;
                }
                for s in &self.steps {
                    let w = s.narration.get(&l.code).map_or(0, |t| count_words(t));
                    let secs = w as f64 / wpm * 60.0;
                    words += w;
                    seconds += secs + STEP_GAP_SECS;
                    if secs > LONG_STEP_SECS {
                        long.push(s.id.clone());
                    }
                }
                LengthEstimate { lang: l.code.clone(), words: words as u32, seconds, long_steps: long }
            })
            .collect()
    }

    /// Problems that stop an export (or make the video worse): missing narration, unknown States and sounds.
    pub fn problems(&self, states: Option<&std::collections::BTreeSet<String>>) -> Vec<String> {
        let mut out = Vec::new();
        if self.languages.is_empty() {
            out.push("the demo has no language".to_owned());
        }
        if self.steps.is_empty() {
            out.push("the demo has no steps".to_owned());
        }
        let mut seen = std::collections::BTreeSet::new();
        for (i, s) in self.steps.iter().enumerate() {
            let n = i + 1;
            if !seen.insert(s.id.as_str()) {
                out.push(format!("step {n}: the id {:?} is used twice", s.id));
            }
            if let Some(known) = states {
                if !known.contains(&s.state) {
                    out.push(format!("step {n}: there is no State {:?}", s.state));
                }
            }
            for l in &self.languages {
                if s.narration.get(&l.code).is_none_or(|t| t.trim().is_empty()) {
                    out.push(format!("step {n} has no narration in {}", l.code));
                }
            }
            if let Some(id) = &s.sound {
                if !self.sounds.iter().any(|x| &x.id == id) {
                    out.push(format!("step {n}: there is no sound {id:?}"));
                }
            }
            if s.label.trim().is_empty() {
                out.push(format!("step {n} has no label"));
            }
        }
        for (name, c) in [("intro", &self.intro), ("outro", &self.outro)] {
            if let Some(c) = c {
                for l in &self.languages {
                    if c.card.get(&l.code).is_none_or(|t| t.trim().is_empty()) {
                        out.push(format!("the {name} card has no heading in {}", l.code));
                    }
                    if c.text.get(&l.code).is_none_or(|t| t.trim().is_empty()) {
                        out.push(format!("the {name} card has no narration in {}", l.code));
                    }
                }
            }
        }
        out
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct LengthEstimate {
    pub lang: String,
    pub words: u32,
    pub seconds: f64,
    /// Steps whose narration runs past [`LONG_STEP_SECS`].
    pub long_steps: Vec<String>,
}

pub fn count_words(text: &str) -> usize {
    text.split_whitespace().count()
}

/// FNV-1a, 64 bit.
pub fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// A file-name-safe id from a title (`Add a panda` is `add-a-panda`).
pub fn slug(name: &str) -> String {
    if name.chars().any(|c| c.is_ascii_alphanumeric()) { state_slug(name) } else { "demo".into() }
}

/// The text a Demo is stored as: pretty-printed, fields in model order, a final newline.
pub fn to_file_text(demo: &Demo) -> String {
    let mut t = serde_json::to_string_pretty(demo).expect("a Demo serializes");
    t.push('\n');
    t
}

/// Where a demo is in its life.
#[derive(Clone, Debug, PartialEq)]
pub enum DemoStatus {
    UpToDate,
    /// Changed since the render at commit `since` (empty: never rendered).
    Stale { since: String, reasons: Vec<String> },
    Rendering,
    Failed(String),
}

impl DemoStatus {
    pub fn kind(&self) -> &'static str {
        match self {
            DemoStatus::UpToDate => "up-to-date",
            DemoStatus::Stale { .. } => "stale",
            DemoStatus::Rendering => "rendering",
            DemoStatus::Failed(_) => "failed",
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::states::model::Target;

    pub fn sample() -> Demo {
        let mut d = Demo::new("add-a-panda", "Add a panda");
        d.description = "How to add an item.".into();
        d.add_language(Language { code: "sl".into(), voice: String::new(), label: String::new(), rate: String::new() });
        d.title.insert("sl".into(), "Dodaj panda".into());
        d.intro = Some(Card { card: BTreeMap::from([("en".into(), "Add a panda".into()), ("sl".into(), "Dodaj panda".into())]), sub: BTreeMap::new(), text: BTreeMap::from([("en".into(), "A short tour.".into()), ("sl".into(), "Kratek ogled.".into())]) });
        let mut s = DemoStep::new("s1", "home", "Open the dialog");
        s.focus = vec![FocusTarget { key: "#add".into(), role: "button".into(), name: "Add".into(), tag: "button".into(), last_box: Some([16.0, 80.0, 60.0, 34.0]), ..FocusTarget::default() }];
        s.action = vec![Step::Click { target: Target { role: Some("button".into()), name: Some("Add".into()), ..Target::default() } }];
        s.narration = BTreeMap::from([("en".into(), "Press Add to open the dialog.".into()), ("sl".into(), "Pritisnite Dodaj.".into())]);
        s.notes = "Mention the shortcut.".into();
        d.add_step(s, None);
        d
    }

    #[test]
    fn the_file_is_stable_and_leaves_empty_parts_out() {
        let d = sample();
        let text = to_file_text(&d);
        assert!(text.starts_with("{\n  \"version\": 1,\n  \"id\": \"add-a-panda\""), "{text}");
        assert!(text.ends_with("}\n"));
        let back: Demo = serde_json::from_str(&text).unwrap();
        assert_eq!(back, d);
        assert_eq!(to_file_text(&back), text, "the same bytes again");
        assert!(!text.contains("\"overlay\": \"none\""), "default overlay left out");
        assert!(!text.contains("\"rendered\""));
        assert!(text.contains("\"box\""));
    }

    #[test]
    fn length_estimates_follow_the_narration() {
        let mut d = sample();
        d.steps[0].narration.insert("en".into(), "word ".repeat(50));
        let e = d.estimate(150.0);
        assert_eq!(e.len(), 2);
        // 50 words at 150 wpm = 20 s, plus the gap, plus the intro card (3 s minimum + gap).
        let en = &e[0];
        assert_eq!(en.words, 53);
        assert!((en.seconds - (20.0 + 1.0 + 3.0 + 1.0)).abs() < 1e-9, "{}", en.seconds);
        assert!(en.long_steps.is_empty());
        d.steps[0].narration.insert("en".into(), "word ".repeat(51));
        assert_eq!(d.estimate(150.0)[0].long_steps, vec!["s1".to_owned()]);
        // A faster voice makes it shorter.
        assert!(d.estimate(200.0)[0].seconds < d.estimate(150.0)[0].seconds);
    }

    #[test]
    fn the_hash_ignores_notes_and_the_render_record() {
        let d = sample();
        let mut e = d.clone();
        e.notes = "changed".into();
        e.steps[0].notes = "other".into();
        e.rendered = Some(Rendered::default());
        assert_eq!(d.content_hash(), e.content_hash());
        e.steps[0].narration.insert("en".into(), "Different.".into());
        assert_ne!(d.content_hash(), e.content_hash());
    }

    #[test]
    fn problems_name_missing_narration() {
        let mut d = sample();
        assert!(d.problems(None).is_empty(), "{:?}", d.problems(None));
        d.steps[0].narration.remove("sl");
        d.steps[0].sound = Some("x".into());
        let p = d.problems(Some(&Default::default()));
        assert!(p.iter().any(|m| m.contains("no narration in sl")), "{p:?}");
        assert!(p.iter().any(|m| m.contains("no State")), "{p:?}");
        assert!(p.iter().any(|m| m.contains("no sound")), "{p:?}");
    }

    #[test]
    fn steps_and_languages_edit() {
        let mut d = sample();
        let id = d.add_step(DemoStep::new("s1", "about", "About"), Some(0));
        assert_eq!(id, "s2", "a taken id is replaced");
        assert_eq!(d.steps[0].state, "about");
        assert!(d.move_step("s2", 5));
        assert_eq!(d.steps[1].id, "s2");
        assert!(d.remove_language("sl"));
        assert!(d.steps.iter().all(|s| !s.narration.contains_key("sl")));
        assert!(!d.remove_language("en"), "the last language stays");
    }
}
