//! The process's system fonts, shared by page rendering (pyro-render) and
//! canvas text: the system font scan (fontique, tens of ms) runs once, on
//! first use, and every user works on a clone. Clones share the scanned system
//! fonts and the loaded font data; fonts a user registers stay its own.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex};

use parley::fontique::{Collection, CollectionOptions, SourceCache};
use parley::FontContext;

static FONTS: LazyLock<Mutex<FontContext>> = LazyLock::new(|| {
    let mut collection = if FORK_SAFE_FONTS.load(Ordering::Relaxed) {
        fork_safe_collection()
    } else {
        Collection::new(CollectionOptions { shared: false, system_fonts: true })
    };
    for font in STARTUP_FONTS.lock().unwrap_or_else(|e| e.into_inner()).iter() {
        collection.register_fonts(font.clone(), None);
    }
    Mutex::new(FontContext { source_cache: SourceCache::new_shared(), collection })
});

/// Fonts [`add_startup_font`] gave, registered when the process's fonts are made.
static STARTUP_FONTS: Mutex<Vec<parley::fontique::Blob<u8>>> = Mutex::new(Vec::new());

/// Adds `font` (TTF/OTF/TTC bytes) to the process's fonts as if it were installed
/// (`serve --font`): found by its family name, as a system font is. Unlike
/// [`register_fonts`], it loads nothing now: the fonts are made, with it, at
/// their first use, so a fork template can be given fonts before it forks. Call
/// before any font use; a font added later is not seen.
pub fn add_startup_font(font: parley::fontique::Blob<u8>) {
    STARTUP_FONTS.lock().unwrap_or_else(|e| e.into_inner()).push(font);
}

static FORK_SAFE_FONTS: AtomicBool = AtomicBool::new(false);

static PREWARMED: AtomicBool = AtomicBool::new(false);

/// Starts the one-time system font scan on a background thread (at most once
/// per process) so it overlaps with network/asset loading on the first
/// styled/asset-bearing page while idle and DOM-only pages pay zero cost.
pub fn prewarm_async() {
    if !PREWARMED.swap(true, Ordering::Relaxed) {
        let _ = std::thread::Builder::new().name("pyro-font-warm".into()).spawn(|| {
            drop(font_context());
        });
    }
}

/// A clone of the process's font context.
pub fn font_context() -> FontContext {
    PREWARMED.store(true, Ordering::Relaxed);
    FONTS.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Adds `font` to the process's fonts: clones made after see it.
pub fn register_fonts(font: parley::fontique::Blob<u8>) {
    FONTS.lock().unwrap_or_else(|e| e.into_inner()).collection.register_fonts(font, None);
}

/// Loads system fonts without the platform font API, now, on this thread
/// (`serve --fork`). macOS's CoreText starts dispatch threads and Objective-C
/// initializers that a later `fork()` cannot survive ("+[NSFontCollection
/// initialize] may have been in progress"); a fork template, and children
/// that fork again, must not use it. Fonts are read from the system font
/// directories instead (memory-mapped), with the generic families and
/// script fallbacks the platform backend would pick. Call before any font use.
pub fn use_fork_safe_fonts() {
    choose_fork_safe_fonts();
    drop(font_context());
}

/// [`use_fork_safe_fonts`] without the scan: the first font use (on any
/// thread, others wait for it) runs it.
pub fn choose_fork_safe_fonts() {
    FORK_SAFE_FONTS.store(true, Ordering::Relaxed);
}

/// Whether [`use_fork_safe_fonts`] was called (fonts never touch CoreText).
pub fn fork_safe_fonts() -> bool {
    FORK_SAFE_FONTS.load(Ordering::Relaxed)
}

/// The system fonts by directory scan: see [`use_fork_safe_fonts`].
fn fork_safe_collection() -> Collection {
    use parley::fontique::{GenericFamily, Script};
    let mut c = Collection::new(CollectionOptions { shared: false, system_fonts: false });
    let mut dirs: Vec<std::path::PathBuf> = if cfg!(target_os = "macos") {
        ["/System/Library/Fonts", "/Library/Fonts"].iter().map(Into::into).collect()
    } else if cfg!(target_os = "windows") {
        let mut d = Vec::new();
        if let Some(windir) = std::env::var_os("WINDIR") {
            d.push(std::path::PathBuf::from(windir).join("Fonts"));
        } else {
            d.push(std::path::PathBuf::from(r"C:\Windows\Fonts"));
        }
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            d.push(std::path::PathBuf::from(local).join("Microsoft").join("Windows").join("Fonts"));
        }
        d
    } else {
        ["/usr/share/fonts", "/usr/local/share/fonts"].iter().map(Into::into).collect()
    };
    if !cfg!(target_os = "windows") {
        if let Some(home) = std::env::var_os("HOME") {
            let home = std::path::PathBuf::from(home);
            dirs.push(if cfg!(target_os = "macos") { home.join("Library/Fonts") } else { home.join(".local/share/fonts") });
        }
    }
    c.load_fonts_from_paths(dirs.iter().filter(|d| d.is_dir()));
    let ids = |c: &mut Collection, names: &[&str]| -> Vec<parley::fontique::FamilyId> {
        names.iter().filter_map(|n| c.family_id(n)).collect()
    };
    // As fontique's CoreText backend (Chromium's macOS defaults), then
    // common Linux families.
    let generics: &[(GenericFamily, &[&str])] = &[
        (GenericFamily::Serif, &["Times", "Times New Roman", "DejaVu Serif", "Liberation Serif"]),
        (GenericFamily::SansSerif, &["Helvetica", "Arial", "DejaVu Sans", "Liberation Sans"]),
        (GenericFamily::Monospace, &["Courier", "Courier New", "Menlo", "DejaVu Sans Mono", "Liberation Mono"]),
        (GenericFamily::Cursive, &["Apple Chancery"]),
        (GenericFamily::Fantasy, &["Papyrus"]),
        (GenericFamily::SystemUi, &["System Font", ".SF NS", "SF Pro", "Helvetica Neue", "Helvetica", "DejaVu Sans"]),
        (GenericFamily::UiSansSerif, &["System Font", ".SF NS", "SF Pro", "Helvetica Neue", "Helvetica"]),
        (GenericFamily::UiSerif, &["New York", "Times"]),
        (GenericFamily::UiMonospace, &["SF Mono", "Menlo", "Courier"]),
        (GenericFamily::Emoji, &["Apple Color Emoji", "Noto Color Emoji"]),
        (GenericFamily::Math, &["STIX Two Math"]),
    ];
    for (generic, names) in generics {
        let families = ids(&mut c, names);
        c.set_generic_families(*generic, families.into_iter());
    }
    // Script fallbacks CoreText would answer for the usual scripts.
    let fallbacks: &[(&[u8; 4], &[&str])] = &[
        (b"Latn", &["Helvetica", "Lucida Grande", "Arial Unicode MS", "DejaVu Sans"]),
        (b"Grek", &["Helvetica", "Lucida Grande", "Arial Unicode MS", "DejaVu Sans"]),
        (b"Cyrl", &["Helvetica", "Lucida Grande", "Arial Unicode MS", "DejaVu Sans"]),
        (b"Hani", &["PingFang SC", "Heiti SC", "Hiragino Sans GB", "Noto Sans CJK SC"]),
        (b"Hans", &["PingFang SC", "Heiti SC", "Hiragino Sans GB", "Noto Sans CJK SC"]),
        (b"Hant", &["PingFang TC", "Heiti TC", "Noto Sans CJK TC"]),
        (b"Jpan", &["Hiragino Sans", "Hiragino Kaku Gothic ProN", "Noto Sans CJK JP"]),
        (b"Hira", &["Hiragino Sans", "Hiragino Kaku Gothic ProN", "Noto Sans CJK JP"]),
        (b"Kana", &["Hiragino Sans", "Hiragino Kaku Gothic ProN", "Noto Sans CJK JP"]),
        (b"Hang", &["Apple SD Gothic Neo", "Noto Sans CJK KR"]),
        (b"Kore", &["Apple SD Gothic Neo", "Noto Sans CJK KR"]),
        (b"Arab", &["Geeza Pro", "Noto Sans Arabic", "DejaVu Sans"]),
        (b"Hebr", &["Arial Hebrew", "Noto Sans Hebrew", "DejaVu Sans"]),
        (b"Thai", &["Thonburi", "Noto Sans Thai"]),
        (b"Deva", &["Kohinoor Devanagari", "Devanagari Sangam MN", "Noto Sans Devanagari"]),
        (b"Zsym", &["Apple Symbols", "Apple Color Emoji", "Noto Color Emoji"]),
        (b"Zsye", &["Apple Color Emoji", "Noto Color Emoji"]),
    ];
    for (script, names) in fallbacks {
        let families = ids(&mut c, names);
        c.set_fallbacks(Script::from_bytes(**script), families.into_iter());
    }
    c
}

/// A face of the process's fonts as the Local Font Access API lists it (`queryLocalFonts()`): its
/// names, and the font it can give as a standalone sfnt file.
pub struct LocalFont {
    pub postscript_name: String,
    pub full_name: String,
    pub family: String,
    pub style: String,
    info: parley::fontique::FontInfo,
}

impl LocalFont {
    /// The face as one sfnt (OpenType) font file. A file with a single font is the file itself; a
    /// face of a collection (`.ttc`) becomes a font of its own, made of the face's tables: the Blob
    /// of `FontData.blob()` is a font whatever the file it is installed in.
    pub fn sfnt(&self) -> Option<Vec<u8>> {
        use skrifa::FontRef;
        let blob = self.info.load(None)?;
        let data = blob.data();
        let font = FontRef::from_index(data, self.info.index()).ok()?;
        if font.ttc_index().is_none() {
            return Some(data.to_vec());
        }
        let directory = font.table_directory();
        let mut tables: Vec<([u8; 4], &[u8])> = directory
            .table_records()
            .iter()
            .filter_map(|record| Some((record.tag().to_be_bytes(), font.table_data(record.tag())?.as_bytes())))
            .collect();
        tables.sort_by_key(|(tag, _)| *tag);
        let count = tables.len();
        // OpenType "table directory": searchRange is 16 * 2^floor(log2(numTables)).
        let entry_selector = count.max(1).ilog2() as u16;
        let search_range = 16u16 << entry_selector;
        let mut out = Vec::with_capacity(12 + 16 * count + tables.iter().map(|(_, t)| (t.len() + 3) & !3).sum::<usize>());
        out.extend_from_slice(&directory.sfnt_version().to_be_bytes());
        out.extend_from_slice(&(count as u16).to_be_bytes());
        out.extend_from_slice(&search_range.to_be_bytes());
        out.extend_from_slice(&entry_selector.to_be_bytes());
        out.extend_from_slice(&((count as u16 * 16).saturating_sub(search_range)).to_be_bytes());
        let mut offset = 12 + 16 * count;
        for (tag, table) in &tables {
            let sum = table
                .chunks(4)
                .map(|word| {
                    let mut bytes = [0u8; 4];
                    bytes[..word.len()].copy_from_slice(word);
                    u32::from_be_bytes(bytes)
                })
                .fold(0u32, u32::wrapping_add);
            out.extend_from_slice(tag);
            out.extend_from_slice(&sum.to_be_bytes());
            out.extend_from_slice(&(offset as u32).to_be_bytes());
            out.extend_from_slice(&(table.len() as u32).to_be_bytes());
            offset += (table.len() + 3) & !3;
        }
        for (_, table) in &tables {
            out.extend_from_slice(table);
            out.resize(out.len().next_multiple_of(4), 0);
        }
        Some(out)
    }
}

/// The names of the face `index` of the font file `data`, if it has the ones the API needs: a
/// PostScript name of printable ASCII (the specification lists no face without one), the full name,
/// and the family and style a platform font list shows (the typographic names, else name IDs 1 and 2).
fn local_names(data: &[u8], index: u32) -> Option<(String, String, String, String)> {
    use skrifa::string::StringId;
    use skrifa::{FontRef, MetadataProvider};
    let font = FontRef::from_index(data, index).ok()?;
    let get = |id: StringId| font.localized_strings(id).english_or_first().map(|s| s.to_string()).filter(|s| !s.is_empty());
    let postscript = get(StringId::POSTSCRIPT_NAME)?;
    if !postscript.bytes().all(|b| (b' '..0x7f).contains(&b)) {
        return None;
    }
    let full = get(StringId::FULL_NAME).unwrap_or_else(|| postscript.clone());
    let family = get(StringId::TYPOGRAPHIC_FAMILY_NAME).or_else(|| get(StringId::FAMILY_NAME))?;
    let style = get(StringId::TYPOGRAPHIC_SUBFAMILY_NAME).or_else(|| get(StringId::SUBFAMILY_NAME)).unwrap_or_else(|| "Regular".into());
    Some((postscript, full, family, style))
}

/// The faces of the process's fonts (the system's, those `serve --font` added as if installed), sorted by
/// PostScript name. Made on first use, once: it reads the name table of every installed face.
pub fn local_fonts() -> &'static [LocalFont] {
    static LIST: std::sync::OnceLock<Vec<LocalFont>> = std::sync::OnceLock::new();
    LIST.get_or_init(|| {
        let mut fonts = font_context();
        let ids: Vec<parley::fontique::FamilyId> = fonts.collection.family_ids().collect();
        let mut list = Vec::new();
        for id in ids {
            let Some(family) = fonts.collection.family(id) else { continue };
            // The bullet face the engine itself registers for list markers is no installed font.
            if family.name() == "Bullet" {
                continue;
            }
            for info in family.fonts() {
                let Some(blob) = info.load(Some(&mut fonts.source_cache)) else { continue };
                let Some((postscript_name, full_name, family_name, style)) = local_names(blob.data(), info.index()) else { continue };
                list.push(LocalFont { postscript_name, full_name, family: family_name, style, info: info.clone() });
            }
        }
        list.sort_by(|a, b| a.postscript_name.cmp(&b.postscript_name).then_with(|| a.full_name.cmp(&b.full_name)));
        list
    })
}
