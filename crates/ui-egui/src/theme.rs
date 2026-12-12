//! Design tokens and fonts.
//!
//! Colours are our own, tuned to read like a modern desktop spreadsheet. Fonts come from the
//! operating system at runtime (nothing bundled): the UI uses the platform UI font, cells use the
//! best available match for the workbook font (Calibri/Carlito/Aptos/Arial…) with egui's built-in
//! fonts as the last resort.

use std::collections::HashMap;
use std::sync::Arc;

use egui::{Color32, FontData, FontDefinitions, FontFamily, FontId, Stroke, Visuals};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tokens {
    pub dark: bool,
    pub window: Color32,
    pub ribbon: Color32,
    pub ribbon_border: Color32,
    pub text: Color32,
    pub text_dim: Color32,
    pub text_disabled: Color32,
    pub accent: Color32,
    pub accent_dark: Color32,
    pub accent_soft: Color32,
    pub hover: Color32,
    pub pressed: Color32,
    pub separator: Color32,
    pub grid_bg: Color32,
    /// Behind the pages in Page Layout view.
    pub desk: Color32,
    pub gridline: Color32,
    pub header_bg: Color32,
    pub header_text: Color32,
    pub header_line: Color32,
    pub header_sel_bg: Color32,
    pub header_sel_text: Color32,
    pub header_all_bg: Color32,
    pub sel_fill: Color32,
    pub sel_border: Color32,
    pub input_bg: Color32,
    pub input_border: Color32,
    pub tab_bar: Color32,
    pub tab_active: Color32,
    pub status_bar: Color32,
    pub cell_text: Color32,
    pub menu_bg: Color32,
    pub shadow: Color32,
    pub danger: Color32,
    /// Info-bar (notice strip) fills, by severity.
    pub notice_warn_bg: Color32,
    pub notice_warn_border: Color32,
    pub notice_info_bg: Color32,
    pub notice_info_border: Color32,
}

impl Tokens {
    pub fn light() -> Tokens {
        Tokens {
            dark: false,
            window: Color32::from_rgb(0xF3, 0xF3, 0xF3),
            ribbon: Color32::from_rgb(0xFF, 0xFF, 0xFF),
            ribbon_border: Color32::from_rgb(0xE3, 0xE3, 0xE3),
            text: Color32::from_rgb(0x24, 0x24, 0x24),
            text_dim: Color32::from_rgb(0x61, 0x61, 0x61),
            text_disabled: Color32::from_rgb(0xB0, 0xB0, 0xB0),
            accent: Color32::from_rgb(0x10, 0x7C, 0x41),
            accent_dark: Color32::from_rgb(0x0B, 0x5E, 0x31),
            accent_soft: Color32::from_rgb(0xDF, 0xF1, 0xE6),
            hover: Color32::from_rgb(0xEB, 0xEB, 0xEB),
            pressed: Color32::from_rgb(0xDD, 0xDD, 0xDD),
            separator: Color32::from_rgb(0xE0, 0xE0, 0xE0),
            grid_bg: Color32::WHITE,
            desk: Color32::from_rgb(0xDE, 0xDE, 0xDE),
            gridline: Color32::from_rgb(0xE1, 0xE1, 0xE1),
            header_bg: Color32::from_rgb(0xF8, 0xF8, 0xF8),
            header_text: Color32::from_rgb(0x42, 0x42, 0x42),
            header_line: Color32::from_rgb(0xD6, 0xD6, 0xD6),
            header_sel_bg: Color32::from_rgb(0xE1, 0xE1, 0xE1),
            header_sel_text: Color32::from_rgb(0x10, 0x7C, 0x41),
            header_all_bg: Color32::from_rgb(0xC8, 0xE6, 0xD3),
            sel_fill: Color32::from_rgba_unmultiplied(0x10, 0x7C, 0x41, 0x1C),
            sel_border: Color32::from_rgb(0x10, 0x7C, 0x41),
            input_bg: Color32::WHITE,
            input_border: Color32::from_rgb(0xD1, 0xD1, 0xD1),
            tab_bar: Color32::from_rgb(0xF3, 0xF3, 0xF3),
            tab_active: Color32::WHITE,
            status_bar: Color32::from_rgb(0xF3, 0xF3, 0xF3),
            cell_text: Color32::BLACK,
            menu_bg: Color32::WHITE,
            shadow: Color32::from_black_alpha(40),
            danger: Color32::from_rgb(0xC4, 0x2B, 0x1C),
            notice_warn_bg: Color32::from_rgb(0xFF, 0xF4, 0xCE),
            notice_warn_border: Color32::from_rgb(0xF0, 0xC3, 0x6E),
            notice_info_bg: Color32::from_rgb(0xEA, 0xF2, 0xFB),
            notice_info_border: Color32::from_rgb(0xB9, 0xD2, 0xEC),
        }
    }

    pub fn dark() -> Tokens {
        Tokens {
            dark: true,
            window: Color32::from_rgb(0x29, 0x29, 0x29),
            ribbon: Color32::from_rgb(0x33, 0x33, 0x33),
            ribbon_border: Color32::from_rgb(0x40, 0x40, 0x40),
            text: Color32::from_rgb(0xEE, 0xEE, 0xEE),
            text_dim: Color32::from_rgb(0xB0, 0xB0, 0xB0),
            text_disabled: Color32::from_rgb(0x70, 0x70, 0x70),
            accent: Color32::from_rgb(0x5C, 0xC5, 0x87),
            accent_dark: Color32::from_rgb(0x3F, 0xA8, 0x6C),
            accent_soft: Color32::from_rgb(0x23, 0x45, 0x31),
            hover: Color32::from_rgb(0x42, 0x42, 0x42),
            pressed: Color32::from_rgb(0x4D, 0x4D, 0x4D),
            separator: Color32::from_rgb(0x48, 0x48, 0x48),
            grid_bg: Color32::WHITE,
            desk: Color32::from_rgb(0x3A, 0x3A, 0x3A),
            gridline: Color32::from_rgb(0xE1, 0xE1, 0xE1),
            header_bg: Color32::from_rgb(0x30, 0x30, 0x30),
            header_text: Color32::from_rgb(0xCC, 0xCC, 0xCC),
            header_line: Color32::from_rgb(0x45, 0x45, 0x45),
            header_sel_bg: Color32::from_rgb(0x45, 0x45, 0x45),
            header_sel_text: Color32::from_rgb(0x5C, 0xC5, 0x87),
            header_all_bg: Color32::from_rgb(0x2E, 0x55, 0x3E),
            sel_fill: Color32::from_rgba_unmultiplied(0x10, 0x7C, 0x41, 0x24),
            sel_border: Color32::from_rgb(0x10, 0x7C, 0x41),
            input_bg: Color32::from_rgb(0x1F, 0x1F, 0x1F),
            input_border: Color32::from_rgb(0x50, 0x50, 0x50),
            tab_bar: Color32::from_rgb(0x29, 0x29, 0x29),
            tab_active: Color32::from_rgb(0x3A, 0x3A, 0x3A),
            status_bar: Color32::from_rgb(0x29, 0x29, 0x29),
            cell_text: Color32::BLACK,
            menu_bg: Color32::from_rgb(0x30, 0x30, 0x30),
            shadow: Color32::from_black_alpha(90),
            danger: Color32::from_rgb(0xF1, 0x70, 0x5F),
            notice_warn_bg: Color32::from_rgb(0x4A, 0x3F, 0x1E),
            notice_warn_border: Color32::from_rgb(0x7A, 0x67, 0x30),
            notice_info_bg: Color32::from_rgb(0x24, 0x33, 0x44),
            notice_info_border: Color32::from_rgb(0x3B, 0x55, 0x72),
        }
    }

    pub fn get(ctx: &egui::Context) -> Tokens {
        if ctx.global_style().visuals.dark_mode { Tokens::dark() } else { Tokens::light() }
    }
}

pub const UI: &str = "ui";
pub const UI_BOLD: &str = "ui-bold";
pub const CELL: &str = "cell";
pub const CELL_BOLD: &str = "cell-bold";
pub const CELL_ITALIC: &str = "cell-italic";
pub const CELL_BOLD_ITALIC: &str = "cell-bold-italic";
pub const SERIF: &str = "serif";
pub const MONO: &str = "mono";

pub fn ui_font(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(UI.into()))
}
pub fn ui_bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(UI_BOLD.into()))
}

/// The font family to use for a cell font name and weight.
///
/// When the name is an installed font whose faces were bound by [`font_definitions`], that family
/// is used; otherwise the name is bucketed to one of the built-in roles (mono/serif/cell). egui
/// panics on a family that was never bound, so the installed branch is gated on
/// [`crate::fonts::is_bound`] and never names a family egui hasn't been given.
///
/// Called for every drawn cell, so the answer is memoized per `(name, bold, italic)` until the bound
/// set changes (the lookup allocates nothing; a miss builds the role keys once).
pub fn cell_family(name: &str, bold: bool, italic: bool) -> FontFamily {
    /// Names remembered before the cache starts over (a workbook can hold any number of names).
    const MAX_NAMES: usize = 512;
    type Cache = (u64, HashMap<String, [Option<FontFamily>; 4]>);
    thread_local! {
        static CACHE: std::cell::RefCell<Cache> = std::cell::RefCell::new((0, HashMap::new()));
    }
    let slot = usize::from(bold) * 2 + usize::from(italic);
    let generation = crate::fonts::bound_generation();
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        if c.0 != generation {
            *c = (generation, HashMap::new());
        }
        if let Some(f) = c.1.get(name).and_then(|slots| slots[slot].clone()) {
            return f;
        }
        let f = resolve_cell_family(name, bold, italic);
        if c.1.len() >= MAX_NAMES {
            c.1.clear();
        }
        c.1.entry(name.to_string()).or_default()[slot] = Some(f.clone());
        f
    })
}

fn resolve_cell_family(name: &str, bold: bool, italic: bool) -> FontFamily {
    // A font the host uploaded wins, whatever the case of the name.
    let uploaded = crate::fonts::uploaded_role_key(name, bold, italic);
    if crate::fonts::is_bound(&uploaded) {
        return FontFamily::Name(uploaded.into());
    }
    let role = crate::fonts::role_key(name, bold, italic);
    if crate::fonts::is_bound(&role) {
        return FontFamily::Name(role.into());
    }
    // A build with the Office-compatible set embedded (the PPM web build) draws every name with it;
    // a family it doesn't embed (Inter) is drawn with Carlito.
    let family = match crate::fonts::office_family(name) {
        "Inter" => "Carlito",
        family => family,
    };
    let office = crate::fonts::office_role_key(family, bold, italic);
    if crate::fonts::is_bound(&office) {
        return FontFamily::Name(office.into());
    }
    // A build that leaves the set out fetches the family now (once); this text is drawn with a
    // fallback until its faces arrive and the font set is rebuilt.
    if lazy_family(family) {
        crate::fonts::want_lazy(family);
    }
    // A Korean face that isn't bound falls to NanumGothic, which draws Hangul.
    if family != "NanumGothic" && crate::fonts::is_korean_family(family) {
        let gothic = crate::fonts::office_role_key("NanumGothic", bold, italic);
        if crate::fonts::is_bound(&gothic) {
            return FontFamily::Name(gothic.into());
        }
    }
    let lower = name.to_ascii_lowercase();
    if lower.contains("courier") || lower.contains("mono") || lower.contains("consolas") {
        return FontFamily::Name(MONO.into());
    }
    if lower.contains("times")
        || lower.contains("georgia")
        || lower.contains("cambria")
        || lower.contains("serif") && !lower.contains("sans")
        || lower.contains("garamond")
    {
        return FontFamily::Name(SERIF.into());
    }
    FontFamily::Name(
        match (bold, italic) {
            (true, true) => CELL_BOLD_ITALIC,
            (true, false) => CELL_BOLD,
            (false, true) => CELL_ITALIC,
            (false, false) => CELL,
        }
        .into(),
    )
}

/// Whether epaint can open face `index` of this font file and it maps characters to glyphs.
/// epaint panics (in `Context::set_fonts`, i.e. on startup) on a face it can't open, so every font
/// file we did not ship is checked first with the same parser and the same call epaint makes
/// (`skrifa::FontRef::from_index`): a corrupt file, something that is not an sfnt at all, or a
/// collection index past the end is rejected instead of crashing the app (#226). A face whose
/// character map is unreadable (a truncated file) would open but draw nothing, so it is refused
/// too and the next candidate gets its turn.
pub(crate) fn font_parses(bytes: &[u8], index: u32) -> bool {
    use skrifa::MetadataProvider;
    skrifa::FontRef::from_index(bytes, index).is_ok_and(|font| font.charmap().has_map())
}

/// Loads the first candidate that exists and parses. A file that exists but can't be parsed is
/// skipped with a warning and the next candidate is tried.
#[cfg(not(target_arch = "wasm32"))]
fn try_load(paths: &[(&str, u32)]) -> Option<FontData> {
    for (p, index) in paths {
        if let Ok(bytes) = std::fs::read(p) {
            if !font_parses(&bytes, *index) {
                log::warn!("skipping font {p} (face {index}): not a font file egui can read");
                continue;
            }
            let mut fd = FontData::from_owned(bytes);
            fd.index = *index;
            return Some(fd);
        }
    }
    None
}

/// Last line of defence before [`FontDefinitions`] reach egui: drops every face epaint could not
/// parse (and its key from every family), so a bad font costs a fallback, never a crash.
pub(crate) fn drop_unparseable_fonts(fonts: &mut FontDefinitions) {
    let bad: Vec<String> = fonts.font_data.iter().filter(|(_, fd)| !font_parses(&fd.font, fd.index)).map(|(k, _)| k.clone()).collect();
    for key in &bad {
        log::warn!("dropping font {key:?}: egui can't parse it");
        fonts.font_data.remove(key);
    }
    if !bad.is_empty() {
        for chain in fonts.families.values_mut() {
            chain.retain(|k| !bad.contains(k));
        }
    }
}

#[cfg(target_arch = "wasm32")]
fn try_load(_paths: &[(&str, u32)]) -> Option<FontData> {
    None
}

fn home_fonts(file: &str) -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    format!("{home}/Library/Fonts/{file}")
}

/// Candidate font files per role, in preference order.
fn candidates(role: &str) -> Vec<(String, u32)> {
    let mac_sys = "/System/Library/Fonts";
    let mac_sup = "/System/Library/Fonts/Supplemental";
    let win = std::env::var("WINDIR").map(|w| format!("{w}\\Fonts")).unwrap_or_else(|_| "C:\\Windows\\Fonts".into());
    // ChromeOS's Linux container (Crostini) mounts the host's fonts under `chromeos/` (#1762).
    let lin = ["/usr/share/fonts/truetype", "/usr/share/fonts", "/usr/local/share/fonts", "/usr/share/fonts/TTF", "/usr/share/fonts/chromeos"];
    let mut v: Vec<(String, u32)> = Vec::new();
    let mut add = |s: String, i: u32| v.push((s, i));
    match role {
        "ui" => {
            add(format!("{mac_sys}/SFNS.ttf"), 0);
            add(format!("{mac_sys}/HelveticaNeue.ttc"), 0);
            add(format!("{win}\\segoeui.ttf"), 0);
            for d in lin {
                add(format!("{d}/cantarell/Cantarell-Regular.otf"), 0);
                add(format!("{d}/noto/NotoSans-Regular.ttf"), 0);
                add(format!("{d}/dejavu/DejaVuSans.ttf"), 0);
                add(format!("{d}/liberation/LiberationSans-Regular.ttf"), 0);
            }
            // Fedora keeps each family in its own package folder (#54).
            add("/usr/share/fonts/abattis-cantarell-fonts/Cantarell-Regular.otf".into(), 0);
            add("/usr/share/fonts/google-noto/NotoSans-Regular.ttf".into(), 0);
            add("/usr/share/fonts/dejavu-sans-fonts/DejaVuSans.ttf".into(), 0);
            add("/usr/share/fonts/liberation-sans-fonts/LiberationSans-Regular.ttf".into(), 0);
        }
        "ui-bold" => {
            add(format!("{mac_sys}/HelveticaNeue.ttc"), 1);
            add(format!("{win}\\segoeuib.ttf"), 0);
            for d in lin {
                add(format!("{d}/noto/NotoSans-Bold.ttf"), 0);
                add(format!("{d}/dejavu/DejaVuSans-Bold.ttf"), 0);
                add(format!("{d}/liberation/LiberationSans-Bold.ttf"), 0);
            }
            add("/usr/share/fonts/google-noto/NotoSans-Bold.ttf".into(), 0);
            add("/usr/share/fonts/dejavu-sans-fonts/DejaVuSans-Bold.ttf".into(), 0);
            add("/usr/share/fonts/liberation-sans-fonts/LiberationSans-Bold.ttf".into(), 0);
        }
        "cell" | "cell-bold" | "cell-italic" | "cell-bold-italic" => {
            let (carlito, calibri_win, calibri_mac, arial_mac, arial_win, lib, dejavu) = match role {
                "cell" => {
                    ("Carlito-Regular.ttf", "calibri.ttf", "Calibri.ttf", "Arial.ttf", "arial.ttf", "LiberationSans-Regular.ttf", "DejaVuSans.ttf")
                }
                "cell-bold" => (
                    "Carlito-Bold.ttf",
                    "calibrib.ttf",
                    "Calibri Bold.ttf",
                    "Arial Bold.ttf",
                    "arialbd.ttf",
                    "LiberationSans-Bold.ttf",
                    "DejaVuSans-Bold.ttf",
                ),
                "cell-italic" => (
                    "Carlito-Italic.ttf",
                    "calibrii.ttf",
                    "Calibri Italic.ttf",
                    "Arial Italic.ttf",
                    "ariali.ttf",
                    "LiberationSans-Italic.ttf",
                    "DejaVuSans-Oblique.ttf",
                ),
                _ => (
                    "Carlito-BoldItalic.ttf",
                    "calibriz.ttf",
                    "Calibri Bold Italic.ttf",
                    "Arial Bold Italic.ttf",
                    "arialbi.ttf",
                    "LiberationSans-BoldItalic.ttf",
                    "DejaVuSans-BoldOblique.ttf",
                ),
            };
            // Calibri if the user has it installed system-wide (never from an Office bundle).
            add(format!("/Library/Fonts/{calibri_mac}"), 0);
            add(home_fonts(calibri_mac), 0);
            add(format!("{win}\\{calibri_win}"), 0);
            for d in lin {
                add(format!("{d}/crosextra/{carlito}"), 0);
                add(format!("{d}/carlito/{carlito}"), 0);
            }
            add(home_fonts(carlito), 0);
            add(format!("{mac_sup}/{arial_mac}"), 0);
            add(format!("{win}\\{arial_win}"), 0);
            for d in lin {
                add(format!("{d}/liberation/{lib}"), 0);
                add(format!("{d}/dejavu/{dejavu}"), 0);
            }
        }
        "serif" => {
            add(format!("{mac_sup}/Times New Roman.ttf"), 0);
            add(format!("{win}\\times.ttf"), 0);
            for d in lin {
                add(format!("{d}/liberation/LiberationSerif-Regular.ttf"), 0);
                add(format!("{d}/dejavu/DejaVuSerif.ttf"), 0);
            }
        }
        "mono" => {
            add(format!("{mac_sys}/SFNSMono.ttf"), 0);
            add(format!("{mac_sys}/Menlo.ttc"), 0);
            add(format!("{win}\\consola.ttf"), 0);
            for d in lin {
                add(format!("{d}/dejavu/DejaVuSansMono.ttf"), 0);
            }
        }
        _ => {}
    }
    v
}

/// Builds the font set from system fonts (with egui's defaults as fallback), with the default
/// (non-Japanese) Han order. Never reads the host locale, so tests and snapshots are stable.
pub fn font_definitions() -> FontDefinitions {
    font_definitions_for_language(crate::i18n::Language::En)
}

/// Which Han face leads the fallback chain. Both Han faces cover kana and most kanji, so this only
/// decides glyph shapes (and which face catches a glyph the other lacks); switching between two
/// languages with the same order needs no font rebuild.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HanOrder {
    /// Japanese glyph shapes first (the interface is Japanese).
    Japanese,
    /// Simplified Chinese first: the widest Han coverage, for every other interface language.
    Chinese,
}

impl HanOrder {
    pub fn of(language: crate::i18n::Language) -> Self {
        if language == crate::i18n::Language::Ja { Self::Japanese } else { Self::Chinese }
    }
}

/// Builds the font set with the Han fallback faces ordered for the interface language.
pub fn font_definitions_for_language(language: crate::i18n::Language) -> FontDefinitions {
    font_definitions_with(language, &[])
}

/// [`font_definitions_for_language`] that also binds the workbook fonts in `used` that are
/// installed, so cells set in them render with them; the rest fall back to the roles. The bound
/// families are recorded in [`crate::fonts`] so [`cell_family`] only names a family egui has.
pub fn font_definitions_with(language: crate::i18n::Language, used: &[String]) -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    let base_prop: Vec<String> = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let base_mono: Vec<String> = fonts.families.get(&FontFamily::Monospace).cloned().unwrap_or_default();
    let mut bound: Vec<String> = Vec::new();
    // The non-Latin fallback faces have to sit at the end of each chain: a Latin font owns Latin,
    // and epaint picks the first face that has the glyph, so they only catch their own scripts.
    let fallback = load_fallback(&mut fonts, HanOrder::of(language));
    for role in [UI, UI_BOLD, CELL, CELL_BOLD, CELL_ITALIC, CELL_BOLD_ITALIC, SERIF, MONO] {
        let paths = candidates(role);
        let refs: Vec<(&str, u32)> = paths.iter().map(|(p, i)| (p.as_str(), *i)).collect();
        let mut chain: Vec<String> = Vec::new();
        if let Some(fd) = try_load(&refs) {
            let key = format!("sys-{role}");
            fonts.font_data.insert(key.clone(), Arc::new(fd));
            chain.push(key);
        } else if role == UI_BOLD {
            chain.push(format!("sys-{UI}"));
        } else if role.starts_with("cell-") {
            chain.push(format!("sys-{CELL}"));
        }
        chain.extend(if role == MONO { base_mono.clone() } else { base_prop.clone() });
        chain.extend(fallback.iter().cloned());
        chain.retain(|k| fonts.font_data.contains_key(k));
        fonts.families.insert(FontFamily::Name(role.into()), chain);
        bound.push(role.to_string());
    }
    // Installed workbook fonts, so a cell's chosen font actually renders in it.
    for family in crate::fonts::installed_among(used) {
        bound.extend(crate::fonts::bind_family(&mut fonts, &family));
    }
    bound.extend(bind_office(&mut fonts, &base_prop, &base_mono, &fallback));
    // Faces of the set fetched at run time (a build that leaves the set out): bound under the same keys.
    let base_of = |family: &str| if matches!(family, "Liberation Mono" | "NanumGothicCoding") { base_mono.clone() } else { base_prop.clone() };
    bound.extend(crate::fonts::bind_lazy(&mut fonts, &base_of, &fallback));
    // Fonts the host uploaded come last, so they replace an installed font of the same name.
    bound.extend(crate::fonts::bind_uploaded(&mut fonts, &base_prop, &fallback));
    // Interface text (formula bar, name box, dialogs) falls back to the cell font before the
    // script faces: whatever a cell can draw, the formula bar can draw too, even where no script
    // fallback face was found (#349: macOS UI font without Hebrew, cells in Arial with it).
    let cell_key = format!("sys-{CELL}");
    if fonts.font_data.contains_key(&cell_key) {
        for role in [UI, UI_BOLD, SERIF, MONO] {
            if let Some(chain) = fonts.families.get_mut(&FontFamily::Name(role.into()))
                && !chain.contains(&cell_key)
            {
                let at = chain.iter().position(|k| fallback.contains(k)).unwrap_or(chain.len());
                chain.insert(at, cell_key.clone());
            }
        }
    }
    // Default proportional text in widgets uses the UI font.
    if let Some(ui) = fonts.families.get(&FontFamily::Name(UI.into())).cloned() {
        fonts.families.insert(FontFamily::Proportional, ui);
    }
    drop_unparseable_fonts(&mut fonts);
    // Only families egui still has data for count as bound (a dropped face can empty a chain).
    bound.retain(|f| fonts.families.get(&FontFamily::Name(f.as_str().into())).is_some_and(|c| !c.is_empty()));
    crate::fonts::set_bound(bound);
    fonts
}

/// Loads the system non-Latin fallback faces (one file per script family) and returns their keys so
/// every family can carry them as fallback. egui's bundled fonts have no coverage beyond Latin, so
/// without this a Thai, Hebrew, Japanese or Chinese workbook shows tofu boxes even though the text
/// was read correctly. With a face installed those scripts get real glyphs instead of tofu; nothing
/// is bundled, and a machine without the face keeps the old behaviour.
#[cfg(not(target_arch = "wasm32"))]
fn load_fallback(fonts: &mut FontDefinitions, han: HanOrder) -> Vec<String> {
    let mut keys = Vec::new();
    // Files already loaded as a fallback face. A file serves at most one key: the region-merged
    // Noto Sans CJK .ttc found for Han also carries Hangul (and Tahoma carries both Thai and
    // Hebrew), so loading it again for a later script would only duplicate tens of MB in memory.
    let mut loaded: Vec<String> = Vec::new();
    for (key, cands) in fallback_faces(han) {
        for (path, index) in &cands {
            if loaded.contains(path) {
                break; // a face loaded for an earlier script already covers this one
            }
            if let Some(fd) = try_load(&[(path.as_str(), *index)]) {
                fonts.font_data.insert(key.to_string(), Arc::new(fd));
                keys.push(key.to_string());
                loaded.push(path.clone());
                break;
            }
        }
    }
    keys
}

// The Office-compatible faces a web build embeds (see `build.rs`); empty elsewhere and without
// `CRAFT_FONTS_DIR`.
include!(concat!(env!("OUT_DIR"), "/office_fonts.rs"));

/// Is `family` one the build left out of the wasm, to be fetched when a document names it?
pub fn lazy_family(family: &str) -> bool {
    LAZY_FONTS.iter().any(|f| f.0 == family)
}

/// The faces of a left-out `family`: `(style, path under the font set, e.g. fonts/carlito/Carlito-Bold.ttf)`.
pub fn lazy_faces(family: &str) -> Vec<(&'static str, &'static str)> {
    LAZY_FONTS.iter().filter(|f| f.0 == family).map(|f| (f.1, f.2)).collect()
}

/// Binds the embedded Office-compatible families as cell fonts (see [`crate::fonts::office_family`]),
/// plus NanumGothic from the Korean fallback face (and the embedded Bold), and returns their role
/// keys. Nothing without the embedded set.
fn bind_office(fonts: &mut FontDefinitions, base: &[String], base_mono: &[String], fallback: &[String]) -> Vec<String> {
    let mut bound = Vec::new();
    for family in OFFICE_FAMILIES.iter().copied() {
        let faces: Vec<(&str, &'static [u8])> = OFFICE_FONTS.iter().filter(|f| f.0 == family).map(|f| (f.1, f.2)).collect();
        // The monospaced families fall back to egui's monospaced defaults, the others to the proportional ones.
        let base = if matches!(family, "Liberation Mono" | "NanumGothicCoding") { base_mono } else { base };
        bound.extend(crate::fonts::bind_embedded(fonts, family, &faces, base, fallback));
    }
    let bold = OFFICE_FONTS.iter().find(|f| (f.0, f.1) == ("NanumGothic", "Bold")).map(|f| f.2);
    bound.extend(bind_nanum_gothic(fonts, base, fallback, bold));
    bound
}

/// NanumGothic's four roles. The Regular face is already in `fonts` (the Korean fallback), so it is
/// bound by key, not embedded twice; `bold` (the embedded Bold face) serves the bold roles, which
/// otherwise use the Regular too. The other fallback faces (the Japanese one) close the chain like
/// every other office family's, so kana and the symbols NanumGothic lacks (℃) do not draw as boxes.
fn bind_nanum_gothic(fonts: &mut FontDefinitions, base: &[String], fallback: &[String], bold: Option<&'static [u8]>) -> Vec<String> {
    let mut bound = Vec::new();
    let Some(korean) = fallback.iter().find(|k| *k == "web-korean") else { return bound };
    let bold_key = bold.map(|bytes| {
        let key = "office-src:NanumGothic:Bold".to_string();
        fonts.font_data.entry(key.clone()).or_insert_with(|| Arc::new(FontData::from_static(bytes)));
        key
    });
    for (is_bold, italic) in [(false, false), (true, false), (false, true), (true, true)] {
        let role = crate::fonts::office_role_key("NanumGothic", is_bold, italic);
        let face = if is_bold { bold_key.as_ref().unwrap_or(korean) } else { korean };
        let rest = fallback.iter().filter(|k| *k != face).cloned();
        let chain: Vec<String> = std::iter::once(face.clone()).chain(base.iter().cloned()).chain(rest).collect();
        fonts.families.insert(FontFamily::Name(role.clone().into()), chain);
        bound.push(role);
    }
    bound
}

/// The families among `faces` (`(family, file bytes)`) with at least one face that draws Hangul
/// (U+AC00 in the file's cmap), sorted A–Z without regard to case. The PPM font menu lists these.
pub(crate) fn hangul_families<'a>(faces: impl IntoIterator<Item = (&'a str, &'a [u8])>) -> Vec<String> {
    use skrifa::MetadataProvider;
    let mut out: Vec<String> = Vec::new();
    for (family, bytes) in faces {
        let draws = skrifa::FontRef::new(bytes).is_ok_and(|f| f.charmap().map('\u{AC00}').is_some());
        if draws && !out.iter().any(|o| o.eq_ignore_ascii_case(family)) {
            out.push(family.to_string());
        }
    }
    out.sort_by_key(|a| a.to_lowercase());
    out
}

/// `(English family, Korean family name)` for each of `faces` (`(family, file bytes)`) whose `name`
/// table has a Korean family name (typographic, else legacy; language `ko`): 나눔고딕, 검은고딕…
/// A family without one (Pretendard) is left out. The PPM font menu shows these in the Korean interface.
pub(crate) fn korean_names<'a>(faces: impl IntoIterator<Item = (&'a str, &'a [u8])>) -> Vec<(String, String)> {
    use skrifa::{MetadataProvider, string::StringId};
    let mut out: Vec<(String, String)> = Vec::new();
    for (family, bytes) in faces {
        let Ok(font) = skrifa::FontRef::new(bytes) else { continue };
        let korean = [StringId::TYPOGRAPHIC_FAMILY_NAME, StringId::FAMILY_NAME].into_iter().find_map(|id| {
            font.localized_strings(id).find(|s| s.language().is_some_and(|l| l.eq_ignore_ascii_case("ko") || l.to_ascii_lowercase().starts_with("ko-"))).map(|s| {
                s.chars().take(128).collect::<String>().trim().to_string()
            })
        });
        if let Some(ko) = korean.filter(|k| !k.is_empty() && !k.eq_ignore_ascii_case(family))
            && !out.iter().any(|(e, _)| e.eq_ignore_ascii_case(family))
        {
            out.push((family.to_string(), ko));
        }
    }
    out
}

/// [`korean_names`] of the embedded faces (empty without the embedded set).
pub(crate) fn embedded_korean_names() -> &'static [(String, String)] {
    static CACHE: std::sync::OnceLock<Vec<(String, String)>> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| {
        #[cfg(target_arch = "wasm32")]
        let korean = KOREAN_FONT.map(|b| ("NanumGothic", b));
        #[cfg(not(target_arch = "wasm32"))]
        let korean: Option<(&str, &[u8])> = None;
        korean_names(OFFICE_FONTS.iter().map(|f| (f.0, f.2)).chain(korean))
    })
}

/// The embedded families that draw Hangul: what the PPM build's font menu offers (empty without the
/// embedded set).
pub(crate) fn embedded_hangul_families() -> &'static [String] {
    static CACHE: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| {
        #[cfg(target_arch = "wasm32")]
        let korean = KOREAN_FONT.map(|b| ("NanumGothic", b));
        #[cfg(not(target_arch = "wasm32"))]
        let korean: Option<(&str, &[u8])> = None;
        let mut out = hangul_families(OFFICE_FONTS.iter().map(|f| (f.0, f.2)).chain(korean));
        // The left-out Korean families are offered too: picking one fetches it. Their files aren't
        // here to ask, so they are judged by name.
        for f in LAZY_FONTS.iter().filter(|f| crate::fonts::is_korean_family(f.0)) {
            if !out.iter().any(|o| o.eq_ignore_ascii_case(f.0)) {
                out.push(f.0.to_string());
            }
        }
        out.sort_by_key(|a| a.to_lowercase());
        out
    })
}

/// The Korean face a web build embeds (see `build.rs`); `None` without `CRAFT_FONTS_DIR`.
#[cfg(target_arch = "wasm32")]
include!(concat!(env!("OUT_DIR"), "/korean_font.rs"));

/// The Japanese face a web build embeds (see `build.rs`); `None` without one in the font set.
#[cfg(target_arch = "wasm32")]
include!(concat!(env!("OUT_DIR"), "/japanese_font.rs"));

/// The browser has no system fonts: the embedded Korean face is the fallback for Hangul, the
/// embedded Japanese one for kana and the kanji the Korean face lacks.
#[cfg(target_arch = "wasm32")]
fn load_fallback(fonts: &mut FontDefinitions, han: HanOrder) -> Vec<String> {
    let mut keys = Vec::new();
    for key in web_fallback_order(han) {
        let bytes = if key == WEB_KOREAN { KOREAN_FONT } else { JAPANESE_FONT };
        if let Some(bytes) = bytes {
            fonts.font_data.insert(key.into(), Arc::new(FontData::from_static(bytes)));
            keys.push(key.to_string());
        }
    }
    keys
}

#[cfg(any(target_arch = "wasm32", test))]
const WEB_KOREAN: &str = "web-korean";
#[cfg(any(target_arch = "wasm32", test))]
const WEB_JAPANESE: &str = "web-japanese";

/// The embedded fallback faces of a web build, first one first. Both draw kana and the common
/// kanji, so the order decides whose glyph shapes show: the Japanese face leads in a Japanese
/// interface, the Korean one everywhere else (as before there was a Japanese face).
#[cfg(any(target_arch = "wasm32", test))]
fn web_fallback_order(han: HanOrder) -> [&'static str; 2] {
    match han {
        HanOrder::Japanese => [WEB_JAPANESE, WEB_KOREAN],
        HanOrder::Chinese => [WEB_KOREAN, WEB_JAPANESE],
    }
}

/// Every fallback face we look for, in chain order: `(key, candidate files)`. One file per script
/// family is enough — epaint picks the first face with the glyph, and a script's glyphs live in one
/// file. Order only matters between faces that both cover a glyph (Japanese vs Chinese kanji), so
/// the interface language reorders the two Han entries and nothing else.
#[cfg(not(target_arch = "wasm32"))]
fn fallback_faces(han: HanOrder) -> Vec<(&'static str, Vec<(String, u32)>)> {
    let ja = ("sys-cjk-han-ja", cjk_han_japanese());
    let zh = ("sys-cjk-han-zh", cjk_han_simplified());
    let (first, second) = match han {
        HanOrder::Japanese => (ja, zh),
        HanOrder::Chinese => (zh, ja),
    };
    vec![
        first,
        second,
        ("sys-cjk-hangul", cjk_hangul()),
        ("sys-thai", thai()),
        ("sys-hebrew", hebrew()),
        ("sys-symbols", symbols()),
        ("sys-symbols-2", symbols_more()),
    ]
}

/// Linux directories that hold CJK fonts across distributions: Debian/Ubuntu (`opentype/noto`,
/// `truetype/wqy`), Fedora (`google-noto-cjk`), Arch (`noto-cjk`, `wenquanyi`), ChromeOS's Linux
/// container (`chromeos/notocjk`, #1762), plus local and flat layouts.
#[cfg(not(target_arch = "wasm32"))]
const LINUX_CJK_DIRS: [&str; 11] = [
    "/usr/share/fonts/opentype/noto",
    "/usr/share/fonts/google-noto-cjk",
    "/usr/share/fonts/noto-cjk",
    "/usr/share/fonts/truetype/noto",
    "/usr/share/fonts/noto",
    "/usr/share/fonts/truetype",
    "/usr/share/fonts/TTF",
    "/usr/share/fonts",
    "/usr/local/share/fonts",
    "/usr/local/share/fonts/noto-cjk",
    "/usr/share/fonts/chromeos/notocjk",
];

/// Japanese Han + Kana faces (Japanese kanji glyph shapes).
///
/// The region-merged `NotoSansCJK-Regular.ttc` holds one face per locale (JP 0, KR 1, SC 2, TC 3,
/// HK 4) with the same glyph coverage, so the index only picks glyph shapes. Whichever Han list
/// comes first loads it; [`load_fallback`] does not load the same file again for the other.
#[cfg(not(target_arch = "wasm32"))]
fn cjk_han_japanese() -> Vec<(String, u32)> {
    let mac = "/System/Library/Fonts";
    let win = std::env::var("WINDIR").map(|w| format!("{w}\\Fonts")).unwrap_or_else(|_| "C:\\Windows\\Fonts".into());
    let mut v: Vec<(String, u32)> = Vec::new();
    v.push((format!("{win}\\YuGothR.ttc"), 0)); // Yu Gothic
    v.push((format!("{win}\\msgothic.ttc"), 0)); // MS Gothic
    v.push((format!("{mac}/ヒラギノ角ゴシック W3.ttc"), 0)); // Hiragino Sans
    for d in LINUX_CJK_DIRS {
        v.push((format!("{d}/NotoSansCJKjp-Regular.otf"), 0));
        v.push((format!("{d}/NotoSansCJK-Regular.ttc"), 0)); // JP face
    }
    v
}

/// Simplified Chinese Han faces. Loaded apart from the Japanese ones so a glyph one family lacks
/// (simplified-only hanzi in a Japanese font) still falls through to a real glyph.
#[cfg(not(target_arch = "wasm32"))]
fn cjk_han_simplified() -> Vec<(String, u32)> {
    let mac = "/System/Library/Fonts";
    let win = std::env::var("WINDIR").map(|w| format!("{w}\\Fonts")).unwrap_or_else(|_| "C:\\Windows\\Fonts".into());
    let mut v: Vec<(String, u32)> = Vec::new();
    v.push((format!("{win}\\msyh.ttc"), 0)); // Microsoft YaHei
    v.push((format!("{win}\\simsun.ttc"), 0)); // SimSun
    v.push((format!("{win}\\simhei.ttf"), 0)); // SimHei
    v.push((format!("{mac}/Hiragino Sans GB.ttc"), 0)); // ships on every recent macOS
    v.push((format!("{mac}/PingFang.ttc"), 0)); // older macOS only; now a downloadable asset
    for d in LINUX_CJK_DIRS {
        v.push((format!("{d}/NotoSansCJKsc-Regular.otf"), 0));
        v.push((format!("{d}/NotoSansCJK-Regular.ttc"), 2)); // SC face
    }
    for d in LINUX_CJK_DIRS {
        v.push((format!("{d}/wqy/wqy-microhei.ttc"), 0));
        v.push((format!("{d}/wenquanyi/wqy-microhei.ttc"), 0));
        v.push((format!("{d}/wqy-microhei.ttc"), 0));
    }
    v
}

/// Hangul faces (Korean). The Han faces above that come from the region-merged Noto Sans CJK file
/// already carry Hangul; [`load_fallback`] then skips this list rather than load the file twice.
#[cfg(not(target_arch = "wasm32"))]
fn cjk_hangul() -> Vec<(String, u32)> {
    let mac = "/System/Library/Fonts";
    let win = std::env::var("WINDIR").map(|w| format!("{w}\\Fonts")).unwrap_or_else(|_| "C:\\Windows\\Fonts".into());
    let mut v: Vec<(String, u32)> = Vec::new();
    v.push((format!("{win}\\malgun.ttf"), 0)); // Malgun Gothic
    v.push((format!("{mac}/AppleSDGothicNeo.ttc"), 0));
    for d in LINUX_CJK_DIRS {
        v.push((format!("{d}/NotoSansCJKkr-Regular.otf"), 0));
        v.push((format!("{d}/NotoSansCJK-Regular.ttc"), 1)); // KR face
    }
    v
}

/// Thai faces. Windows ships Leelawadee UI and Tahoma/Microsoft Sans Serif (both carry Thai);
/// macOS has Thonburi; Linux usually has Noto Sans Thai or Garuda.
#[cfg(not(target_arch = "wasm32"))]
fn thai() -> Vec<(String, u32)> {
    let mac_sys = "/System/Library/Fonts";
    let mac_sup = "/System/Library/Fonts/Supplemental";
    let win = std::env::var("WINDIR").map(|w| format!("{w}\\Fonts")).unwrap_or_else(|_| "C:\\Windows\\Fonts".into());
    let lin = [
        "/usr/share/fonts/truetype/noto",
        "/usr/share/fonts/opentype/noto",
        "/usr/share/fonts/truetype",
        "/usr/share/fonts",
        "/usr/share/fonts/chromeos/noto", // ChromeOS's Linux container (#1762)
    ];
    let mut v: Vec<(String, u32)> = Vec::new();
    v.push((format!("{win}\\LeelawUI.ttf"), 0)); // Leelawadee UI
    v.push((format!("{win}\\tahoma.ttf"), 0)); // Tahoma
    v.push((format!("{win}\\micross.ttf"), 0)); // Microsoft Sans Serif
    v.push((format!("{mac_sup}/Thonburi.ttc"), 0));
    v.push((format!("{mac_sys}/SukhumvitSet.ttc"), 0));
    for d in lin {
        v.push((format!("{d}/NotoSansThai-Regular.ttf"), 0));
        v.push((format!("{d}/tlwg/Garuda.ttf"), 0));
        v.push((format!("{d}/garuda/Garuda.ttf"), 0));
    }
    v
}

/// Hebrew faces. Windows has David and FrankRuehl (and Tahoma/Courier New carry Hebrew); macOS has
/// Arial Hebrew and David; Linux usually has Noto Sans Hebrew or DejaVu Sans.
#[cfg(not(target_arch = "wasm32"))]
fn hebrew() -> Vec<(String, u32)> {
    let mac_sys = "/System/Library/Fonts";
    let mac_sup = "/System/Library/Fonts/Supplemental";
    let win = std::env::var("WINDIR").map(|w| format!("{w}\\Fonts")).unwrap_or_else(|_| "C:\\Windows\\Fonts".into());
    let lin = [
        "/usr/share/fonts/truetype/noto",
        "/usr/share/fonts/opentype/noto",
        "/usr/share/fonts/truetype",
        "/usr/share/fonts",
        "/usr/share/fonts/chromeos/noto", // ChromeOS's Linux container (#1762)
    ];
    let mut v: Vec<(String, u32)> = Vec::new();
    v.push((format!("{win}\\david.ttf"), 0)); // David
    v.push((format!("{win}\\frank.ttf"), 0)); // FrankRuehl
    v.push((format!("{win}\\tahoma.ttf"), 0)); // Tahoma
    v.push((format!("{mac_sys}/ArialHB.ttc"), 0)); // Arial Hebrew
    v.push((format!("{mac_sys}/SFHebrew.ttf"), 0));
    v.push((format!("{mac_sup}/Arial Hebrew.ttf"), 0));
    v.push((format!("{mac_sup}/David.ttf"), 0));
    v.push((format!("{mac_sys}/LucidaGrande.ttc"), 0));
    v.push((format!("{mac_sys}/Lucida Grande.ttc"), 0));
    for d in lin {
        v.push((format!("{d}/NotoSansHebrew-Regular.ttf"), 0));
        v.push((format!("{d}/dejavu/DejaVuSans.ttf"), 0));
        v.push((format!("{d}/freefont/FreeSans.ttf"), 0));
    }
    v
}

/// Symbol faces behind the UI font. Interface fonts such as Noto Sans and Cantarell (and egui's
/// built-in Ubuntu) lack arrows, check marks, geometric shapes and keyboard symbols (▾ ✓ ✕ ▲ ↳ ⇧),
/// which then render as empty boxes (#197, #54). DejaVu Sans covers most of them; the paths cover
/// Debian/Ubuntu, Fedora and Arch layouts. [`load_fallback`] skips the file if Hebrew already
/// loaded it.
#[cfg(not(target_arch = "wasm32"))]
fn symbols() -> Vec<(String, u32)> {
    let win = std::env::var("WINDIR").map(|w| format!("{w}\\Fonts")).unwrap_or_else(|_| "C:\\Windows\\Fonts".into());
    let mut v: Vec<(String, u32)> = vec![(format!("{win}\\seguisym.ttf"), 0), ("/System/Library/Fonts/Apple Symbols.ttf".into(), 0)];
    for d in [
        "/usr/share/fonts/truetype/dejavu",
        "/usr/share/fonts/dejavu-sans-fonts",
        "/usr/share/fonts/TTF",
        "/usr/share/fonts/dejavu",
        "/usr/share/fonts/truetype/ttf-dejavu",
        "/usr/local/share/fonts/dejavu",
        "/usr/local/share/fonts",
    ] {
        v.push((format!("{d}/DejaVuSans.ttf"), 0));
    }
    v
}

/// A second symbol face for what the first lacks (⌘ and other technical symbols): Noto Sans
/// Symbols 2 where it is installed, or Segoe UI Symbol behind Segoe UI.
#[cfg(not(target_arch = "wasm32"))]
fn symbols_more() -> Vec<(String, u32)> {
    let mut v: Vec<(String, u32)> = Vec::new();
    for d in [
        "/usr/share/fonts/noto",
        "/usr/share/fonts/truetype/noto",
        "/usr/share/fonts/opentype/noto",
        "/usr/share/fonts/google-noto-sans-symbols-2-fonts",
        "/usr/share/fonts/google-noto",
        "/usr/local/share/fonts/noto",
        "/usr/share/fonts/chromeos/noto",
    ] {
        v.push((format!("{d}/NotoSansSymbols2-Regular.ttf"), 0));
    }
    v
}

/// Whether any symbol fallback face is installed (tests skip their glyph checks without one).
pub fn symbol_face_installed() -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        symbols().iter().chain(symbols_more().iter()).any(|(p, _)| std::path::Path::new(p).exists())
    }
    #[cfg(target_arch = "wasm32")]
    {
        false
    }
}

pub fn apply(ctx: &egui::Context, dark: bool) {
    // Install both palettes before System can switch between the style slots.
    for theme in [egui::Theme::Light, egui::Theme::Dark] {
        let dark = theme == egui::Theme::Dark;
        let t = if dark { Tokens::dark() } else { Tokens::light() };
        let mut v = if dark { Visuals::dark() } else { Visuals::light() };
        v.panel_fill = t.window;
        v.window_fill = t.menu_bg;
        v.extreme_bg_color = t.input_bg;
        v.selection.bg_fill = t.accent_soft;
        v.selection.stroke = Stroke::new(1.0, t.accent);
        v.hyperlink_color = t.accent;
        v.widgets.noninteractive.fg_stroke = Stroke::new(1.0, t.text);
        v.widgets.inactive.fg_stroke = Stroke::new(1.0, t.text);
        v.widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
        v.widgets.hovered.weak_bg_fill = t.hover;
        v.widgets.active.weak_bg_fill = t.pressed;
        v.widgets.inactive.bg_stroke = Stroke::new(1.0, t.input_border);
        v.window_corner_radius = egui::CornerRadius::same(10);
        v.menu_corner_radius = egui::CornerRadius::same(8);
        v.popup_shadow = egui::epaint::Shadow { offset: [0, 4], blur: 16, spread: 0, color: t.shadow };
        ctx.set_visuals_of(theme, v);
    }
    ctx.options_mut(|o| o.fallback_theme = egui::Theme::Light);
    ctx.set_theme(if dark { egui::Theme::Dark } else { egui::Theme::Light });
    ctx.all_styles_mut(|s| {
        s.spacing.item_spacing = egui::vec2(6.0, 4.0);
        s.spacing.button_padding = egui::vec2(6.0, 3.0);
        s.spacing.interact_size.y = 22.0;
        s.text_styles.insert(egui::TextStyle::Body, ui_font(13.0));
        s.text_styles.insert(egui::TextStyle::Button, ui_font(13.0));
        s.text_styles.insert(egui::TextStyle::Small, ui_font(11.0));
        s.text_styles.insert(egui::TextStyle::Heading, ui_bold(18.0));
        s.text_styles.insert(egui::TextStyle::Monospace, FontId::new(12.0, FontFamily::Name(MONO.into())));
    });
}

/// Model colour → egui colour.
pub fn color32(rgb: [u8; 3]) -> Color32 {
    Color32::from_rgb(rgb[0], rgb[1], rgb[2])
}

#[cfg(test)]
mod font_binding_tests {
    use super::*;

    /// The families [`font_definitions`] always binds, whatever is installed.
    fn always_bound() -> Vec<String> {
        [UI, UI_BOLD, CELL, CELL_BOLD, CELL_ITALIC, CELL_BOLD_ITALIC, SERIF, MONO].iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_name_that_is_not_an_installed_font_gets_a_built_in_role() {
        let _g = crate::fonts::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // Nothing installed: every name buckets to a role that font_definitions bound.
        crate::fonts::set_bound(always_bound());
        for name in ["", "Calibri", "Courier New", "Times New Roman", "Grossly Missing Font", "\u{1F600}"] {
            for (b, i) in [(false, false), (true, false), (false, true), (true, true)] {
                let FontFamily::Name(fam) = cell_family(name, b, i) else { panic!("{name:?} should name a family") };
                assert!(crate::fonts::is_bound(&fam), "{name:?} {b} {i} → unbound {fam:?}");
            }
        }
    }

    #[test]
    fn a_bound_installed_font_is_used_by_name() {
        let _g = crate::fonts::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let role = crate::fonts::role_key("Ubuntu", true, false);
        crate::fonts::set_bound(always_bound().into_iter().chain([role.clone()]));
        assert!(matches!(cell_family("Ubuntu", true, false), FontFamily::Name(f) if *f == *role));
        // The same family in a style that wasn't bound falls back to a built-in role that is.
        let FontFamily::Name(fallback) = cell_family("Ubuntu", false, true) else { panic!("should name a family") };
        assert!(crate::fonts::is_bound(&fallback), "the fallback is a bound role");
        crate::fonts::set_bound(always_bound());
    }

    /// The exact list shared with the viewer and the render worker, matched case-insensitively;
    /// every other name is Carlito.
    #[test]
    fn document_fonts_map_to_the_office_compatible_families() {
        use crate::fonts::office_family;
        for name in [
            "Calibri",
            "calibri light",
            "Aptos",
            "Aptos Display",
            "Aptos Narrow",
            "Aptos Light",
            "Aptos SemiBold",
            "Segoe UI",
            "Segoe UI Light",
            "Segoe UI Semibold",
            "Segoe UI Semilight",
            "Unknown Font",
            "Arial Black",
            "Lucida Sans",
            "",
        ] {
            assert_eq!(office_family(name), "Carlito", "{name:?}");
        }
        for name in ["Cambria", "Constantia", "Palatino", "Palatino Linotype", "Book Antiqua", "Georgia", "Garamond", "GEORGIA"] {
            assert_eq!(office_family(name), "Caladea", "{name}");
        }
        for name in ["Arial", "ARIAL", " Arial ", "Arial Narrow", "Helvetica", "Helvetica Neue"] {
            assert_eq!(office_family(name), "Liberation Sans", "{name}");
        }
        for name in ["Times New Roman", "Times"] {
            assert_eq!(office_family(name), "Liberation Serif", "{name}");
        }
        for name in ["Courier New", "Courier", "Consolas", "Lucida Console"] {
            assert_eq!(office_family(name), "Liberation Mono", "{name}");
        }
        assert_eq!(office_family("Inter"), "Inter");
        for name in [
            "맑은 고딕",
            "Malgun Gothic",
            "굴림",
            "Gulim",
            "새굴림",
            "New Gulim",
            "돋움",
            "Dotum",
            "함초롬돋움",
            "HCR Dotum",
            "나눔고딕",
            "NanumGothic",
            "HY중고딕",
            "HYGothic-Medium",
            "Noto Sans CJK KR",
            "Apple SD Gothic Neo",
        ] {
            assert_eq!(office_family(name), "NanumGothic", "{name}");
        }
        for name in [
            "바탕",
            "Batang",
            "궁서",
            "Gungsuh",
            "함초롬바탕",
            "HCR Batang",
            "나눔명조",
            "NanumMyeongjo",
            "HY신명조",
            "HYSinMyeongJo-Medium",
            "HY견명조",
            "HYMyeongJo-Extra",
            "한컴바탕",
        ] {
            assert_eq!(office_family(name), "NanumMyeongjo", "{name}");
        }
        for name in ["굴림체", "GulimChe", "돋움체", "DotumChe", "바탕체", "BatangChe", "궁서체", "GungsuhChe", "NanumGothicCoding"] {
            assert_eq!(office_family(name), "NanumGothicCoding", "{name}");
        }
        for name in ["HY헤드라인M", "HYHeadLine-Medium", "HY견고딕", "HYGothic-Extra", "Black Han Sans"] {
            assert_eq!(office_family(name), "Black Han Sans", "{name}");
        }
        assert_eq!(office_family("Pretendard"), "Pretendard");
        // 기본 글꼴 세트(#61): 이름 그대로 자기 글꼴로 그린다(예전에는 NanumGothic으로 보냈다).
        assert_eq!(office_family("Noto Sans KR"), "Noto Sans KR");
        assert_eq!(office_family("Noto Serif KR"), "Noto Serif KR");
        for name in ["Gowun Batang", "고운바탕"] {
            assert_eq!(office_family(name), "Gowun Batang", "{name}");
        }
    }

    /// NanumGothic's bold roles use the embedded Bold face, the regular and italic roles the
    /// Korean fallback face; without a Bold the bold roles use the fallback too.
    #[test]
    fn nanum_gothic_bold_roles_use_the_embedded_bold() {
        const REGULAR: &[u8] = include_bytes!("../../../ppm/fonts-ko/fonts/nanum-gothic/NanumGothic-Regular.ttf");
        const BOLD: &[u8] = include_bytes!("../../../ppm/fonts-ko/fonts/nanum-gothic/NanumGothic-Bold.ttf");
        let mut fonts = FontDefinitions::default();
        fonts.font_data.insert("web-korean".into(), Arc::new(FontData::from_static(REGULAR)));
        let base: Vec<String> = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
        let fallback = vec!["web-korean".to_string()];
        let roles = bind_nanum_gothic(&mut fonts, &base, &fallback, Some(BOLD));
        assert_eq!(roles.len(), 4);
        for (bold, italic) in [(false, false), (true, false), (false, true), (true, true)] {
            let chain = &fonts.families[&FontFamily::Name(crate::fonts::office_role_key("NanumGothic", bold, italic).into())];
            let want = if bold { "office-src:NanumGothic:Bold" } else { "web-korean" };
            assert_eq!(chain.first().map(String::as_str), Some(want), "bold {bold} italic {italic}");
            assert!(chain.iter().all(|k| fonts.font_data.contains_key(k)));
        }
        let plain = bind_nanum_gothic(&mut FontDefinitions::default(), &base, &[], Some(BOLD));
        assert!(plain.is_empty(), "without the fallback face nothing is bound");
        let mut fonts = FontDefinitions::default();
        fonts.font_data.insert("web-korean".into(), Arc::new(FontData::from_static(REGULAR)));
        bind_nanum_gothic(&mut fonts, &base, &fallback, None);
        let chain = &fonts.families[&FontFamily::Name(crate::fonts::office_role_key("NanumGothic", true, false).into())];
        assert_eq!(chain.first().map(String::as_str), Some("web-korean"));
    }

    /// Every embedded Korean face (Pretendard's are CFF OpenType) parses for epaint and maps Hangul,
    /// and the menu's judge keeps exactly the Hangul ones: the Latin Office twins draw no `가`.
    #[test]
    fn the_korean_set_parses_and_the_menu_judges_by_the_cmap() {
        macro_rules! font {
            ($f:literal) => {
                include_bytes!(concat!("../../../ppm/fonts-ko/fonts/", $f))
            };
        }
        let korean: [(&str, &[u8]); 9] = [
            ("NanumGothic", font!("nanum-gothic/NanumGothic-Bold.ttf")),
            ("NanumMyeongjo", font!("nanum-myeongjo/NanumMyeongjo-Regular.ttf")),
            ("NanumMyeongjo", font!("nanum-myeongjo/NanumMyeongjo-Bold.ttf")),
            ("NanumGothicCoding", font!("nanum-gothic-coding/NanumGothicCoding-Regular.ttf")),
            ("NanumGothicCoding", font!("nanum-gothic-coding/NanumGothicCoding-Bold.ttf")),
            ("Black Han Sans", font!("black-han-sans/BlackHanSans-Regular.ttf")),
            ("Pretendard", font!("pretendard/Pretendard-Regular.otf")),
            ("Pretendard", font!("pretendard/Pretendard-Bold.otf")),
            ("pretendard", font!("pretendard/Pretendard-Bold.otf")),
        ];
        for (family, bytes) in &korean {
            assert!(font_parses(bytes, 0), "{family}");
        }
        // The Korean names come from the files' name tables; a family without one stays English.
        assert_eq!(
            korean_names(korean.iter().copied()),
            [
                ("NanumGothic".to_string(), "나눔고딕".to_string()),
                ("NanumMyeongjo".to_string(), "나눔명조".to_string()),
                ("NanumGothicCoding".to_string(), "나눔고딕코딩".to_string()),
                ("Black Han Sans".to_string(), "검은고딕".to_string()),
            ]
        );
        let latin: [(&str, &[u8]); 2] = [
            ("Carlito", font!("carlito/Carlito-Regular.ttf")),
            ("Liberation Sans", font!("liberation-sans/LiberationSans-Regular.ttf")),
        ];
        let all = latin.iter().chain(korean.iter()).copied();
        assert_eq!(hangul_families(all), ["Black Han Sans", "NanumGothic", "NanumGothicCoding", "NanumMyeongjo", "Pretendard"]);
        // Without the embedded set (native tests) the menu has no embedded Korean families.
        assert!(embedded_hangul_families().is_empty());
    }

    /// A Korean family that isn't bound draws in NanumGothic when that is bound, never in a Latin role.
    #[test]
    fn an_unbound_korean_face_falls_to_nanum_gothic() {
        let _g = crate::fonts::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let gothic = crate::fonts::office_role_key("NanumGothic", false, false);
        crate::fonts::set_bound(always_bound().into_iter().chain([gothic.clone()]));
        for name in ["바탕", "굴림체", "HY헤드라인M", "Pretendard"] {
            assert!(matches!(cell_family(name, false, false), FontFamily::Name(f) if *f == *gothic), "{name}");
        }
        crate::fonts::set_bound(always_bound());
    }

    /// Without the embedded set a bound NanumGothic (the Korean fallback face) is the only office
    /// family: `bind_office` binds its four roles by the `web-korean` key, each chain ending in the
    /// proportional base, and `cell_family` names them for the Korean document fonts.
    #[test]
    fn bind_office_binds_nanum_gothic_roles_from_the_korean_face() {
        let _g = crate::fonts::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut fonts = FontDefinitions::default();
        let base: Vec<String> = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
        let base_mono: Vec<String> = fonts.families.get(&FontFamily::Monospace).cloned().unwrap_or_default();
        // No Korean fallback: nothing of NanumGothic is bound.
        assert!(!bind_office(&mut fonts, &base, &base_mono, &[]).iter().any(|r| r.contains("NanumGothic")));
        fonts
            .font_data
            .insert("web-korean".into(), Arc::new(FontData::from_static(include_bytes!("../../../ppm/fonts-ko/fonts/carlito/Carlito-Regular.ttf"))));
        let roles = bind_office(&mut fonts, &base, &base_mono, &["web-korean".to_string()]);
        let nanum: Vec<&String> = roles.iter().filter(|r| r.contains("NanumGothic")).collect();
        assert_eq!(nanum.len(), 4, "{roles:?}");
        for role in &nanum {
            let chain = &fonts.families[&FontFamily::Name(role.as_str().into())];
            assert_eq!(chain.first().map(String::as_str), Some("web-korean"), "{role}");
            assert!(chain.iter().all(|k| fonts.font_data.contains_key(k)), "{role}");
        }
        crate::fonts::set_bound(always_bound().into_iter().chain(roles.clone()));
        let want = crate::fonts::office_role_key("NanumGothic", true, false);
        for name in ["맑은 고딕", "굴림체", "나눔고딕"] {
            assert!(matches!(cell_family(name, true, false), FontFamily::Name(f) if *f == *want), "{name}");
        }
        // Inter is not embedded: it is drawn with Carlito, and with Carlito unbound too it keeps a built-in role.
        assert!(matches!(cell_family("Inter", false, false), FontFamily::Name(f) if &*f == CELL));
        crate::fonts::set_bound(always_bound());
        // With the Japanese fallback loaded too, it closes every NanumGothic chain (kana and ℃ in a
        // Korean-font cell), and the Korean face is not listed twice.
        fonts
            .font_data
            .insert("web-japanese".into(), Arc::new(FontData::from_static(include_bytes!("../../../ppm/fonts-ko/fonts/caladea/Caladea-Bold.ttf"))));
        let roles = bind_office(&mut fonts, &base, &base_mono, &["web-korean".to_string(), "web-japanese".to_string()]);
        let nanum: Vec<&String> = roles.iter().filter(|r| r.contains("NanumGothic")).collect();
        assert_eq!(nanum.len(), 4, "{roles:?}");
        for role in &nanum {
            let chain = &fonts.families[&FontFamily::Name(role.as_str().into())];
            assert_eq!(chain.last().map(String::as_str), Some("web-japanese"), "{role}: {chain:?}");
            assert_eq!(chain.iter().filter(|k| *k == "web-korean").count(), 1, "{role}: {chain:?}");
        }
    }

    /// The memoized answer follows the bound set: it is recomputed when `set_bound` replaces it.
    #[test]
    fn cell_family_answers_follow_the_bound_set() {
        let _g = crate::fonts::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let role = crate::fonts::role_key("Ubuntu", false, false);
        crate::fonts::set_bound(always_bound());
        let before = cell_family("Ubuntu", false, false);
        assert!(matches!(&before, FontFamily::Name(f) if &**f == CELL));
        assert_eq!(cell_family("Ubuntu", false, false), before, "a repeated call answers the same");
        crate::fonts::set_bound(always_bound().into_iter().chain([role.clone()]));
        assert!(matches!(cell_family("Ubuntu", false, false), FontFamily::Name(f) if *f == *role));
        crate::fonts::set_bound(always_bound());
        assert_eq!(cell_family("Ubuntu", false, false), before);
        // Many distinct names do not grow the memo without bound or change any answer.
        for i in 0..2000 {
            assert!(matches!(cell_family(&format!("Font {i}"), i % 2 == 0, false), FontFamily::Name(_)));
        }
    }

    /// The embedded set binds four roles per family, each with data behind it; `cell_family` names
    /// them only once bound, so a build without the set keeps its roles.
    #[test]
    fn embedded_office_faces_are_bound_and_used_by_name() {
        let _g = crate::fonts::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        const CARLITO: &[u8] = include_bytes!("../../../ppm/fonts-ko/fonts/carlito/Carlito-Regular.ttf");
        const CARLITO_BOLD: &[u8] = include_bytes!("../../../ppm/fonts-ko/fonts/carlito/Carlito-Bold.ttf");
        let mut fonts = FontDefinitions::default();
        let base: Vec<String> = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
        let tail = vec!["tail".to_string()];
        fonts.font_data.insert("tail".into(), Arc::new(FontData::from_static(CARLITO)));
        let roles = crate::fonts::bind_embedded(&mut fonts, "Carlito", &[("Regular", CARLITO), ("Bold", CARLITO_BOLD)], &base, &tail);
        assert_eq!(roles.len(), 4);
        for role in &roles {
            let chain = &fonts.families[&FontFamily::Name(role.as_str().into())];
            assert!(chain.iter().all(|k| fonts.font_data.contains_key(k)), "{role} has unbound data");
            assert_eq!(chain.last(), Some(&"tail".to_string()), "{role} ends with the Korean fallback");
        }
        // Bold has its own face; italic (not given) uses Regular.
        assert_ne!(fonts.families[&FontFamily::Name(roles[1].as_str().into())][0], fonts.families[&FontFamily::Name(roles[0].as_str().into())][0]);
        assert_eq!(fonts.families[&FontFamily::Name(roles[2].as_str().into())][0], fonts.families[&FontFamily::Name(roles[0].as_str().into())][0]);
        assert!(
            crate::fonts::bind_embedded(&mut fonts, "Caladea", &[("Bold", CARLITO_BOLD)], &base, &tail).is_empty(),
            "no Regular face, nothing bound"
        );
        drop_unparseable_fonts(&mut fonts);
        assert!(fonts.font_data.keys().any(|k| k.starts_with("office-src:Carlito")), "the faces parse");
        // Unbound: the old roles. Bound: the embedded role, bold and italic as asked.
        crate::fonts::set_bound(always_bound());
        assert!(matches!(cell_family("Calibri", true, false), FontFamily::Name(f) if &*f == CELL_BOLD));
        crate::fonts::set_bound(always_bound().into_iter().chain(roles.clone()));
        assert!(matches!(cell_family("Calibri", true, false), FontFamily::Name(f) if *f == *roles[1]));
        assert!(matches!(cell_family("Aptos Display", false, true), FontFamily::Name(f) if *f == *roles[2]));
        // A family that isn't bound (Cambria → Caladea here) keeps the built-in role.
        assert!(matches!(cell_family("Cambria", false, false), FontFamily::Name(f) if &*f == SERIF));
        crate::fonts::set_bound(always_bound());
    }

    #[test]
    fn arbitrary_names_never_yield_an_unbound_family() {
        let _g = crate::fonts::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // A workbook can hold any font name; none may name a family egui has no data for.
        crate::fonts::set_bound(always_bound());
        for seed in 0..500u32 {
            let name: String =
                (0..(seed % 40)).map(|k| char::from_u32(0x20 + (seed.wrapping_mul(31).wrapping_add(k) % 0x5F)).unwrap_or('x')).collect();
            let FontFamily::Name(fam) = cell_family(&name, seed % 2 == 0, seed % 3 == 0) else { continue };
            assert!(crate::fonts::is_bound(&fam), "{name:?} → unbound {fam:?}");
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::i18n::Language;

    #[test]
    fn fallback_faces_are_appended_to_every_family() {
        // Structural: whatever loaded, the non-Latin fallback keys must sit at the end of each chain
        // (after the Latin/default fonts) so Latin still wins for Latin text, in the language's order.
        for han in [HanOrder::Chinese, HanOrder::Japanese] {
            let language = if han == HanOrder::Japanese { Language::Ja } else { Language::Zh };
            let fonts = font_definitions_for_language(language);
            let fb_keys: Vec<String> =
                fallback_faces(han).into_iter().map(|(k, _)| k.to_string()).filter(|k| fonts.font_data.contains_key(k)).collect();
            if fb_keys.is_empty() {
                return; // no fallback face on this machine (minimal Linux)
            }
            for role in [UI, UI_BOLD, CELL, CELL_BOLD, CELL_ITALIC, CELL_BOLD_ITALIC, SERIF, MONO] {
                let chain = fonts.families.get(&FontFamily::Name(role.into())).map(Vec::as_slice).unwrap_or_default();
                assert!(chain.len() >= fb_keys.len(), "{role} chain too short for its fallback");
                let tail = &chain[chain.len() - fb_keys.len()..];
                assert_eq!(tail, fb_keys.as_slice(), "{role} must end its chain with the fallback faces");
            }
        }
    }

    #[test]
    fn the_web_fallback_leads_with_the_japanese_face_only_in_a_japanese_interface() {
        assert_eq!(web_fallback_order(HanOrder::of(Language::Ja)), [WEB_JAPANESE, WEB_KOREAN]);
        for l in [Language::Ko, Language::En, Language::Zh] {
            assert_eq!(web_fallback_order(HanOrder::of(l)), [WEB_KOREAN, WEB_JAPANESE], "{l:?}");
        }
    }

    #[test]
    fn interface_families_fall_back_to_the_cell_font() {
        // Structural (#349): the formula bar, name box and dialogs draw every script the cells can,
        // so each interface chain carries the cell face, ahead of the script fallback faces.
        let fonts = font_definitions_for_language(Language::En);
        let cell = format!("sys-{CELL}");
        if !fonts.font_data.contains_key(&cell) {
            return; // no system cell font on this machine
        }
        let fb: Vec<String> = fallback_faces(HanOrder::Chinese).into_iter().map(|(k, _)| k.to_string()).collect();
        for family in [FontFamily::Proportional, FontFamily::Name(UI.into()), FontFamily::Name(UI_BOLD.into()), FontFamily::Name(MONO.into())] {
            let chain = fonts.families.get(&family).cloned().unwrap_or_default();
            let at = chain.iter().position(|k| *k == cell);
            assert!(at.is_some(), "{family:?} lacks the cell face: {chain:?}");
            let first_fb = chain.iter().position(|k| fb.contains(k)).unwrap_or(chain.len());
            assert!(at.unwrap_or(usize::MAX) < first_fb, "{family:?}: cell face must precede the script faces");
        }
    }

    #[test]
    fn language_reorders_only_the_han_faces() {
        let keys = |han| fallback_faces(han).into_iter().map(|(k, _)| k).collect::<Vec<_>>();
        assert_eq!(
            keys(HanOrder::Japanese),
            ["sys-cjk-han-ja", "sys-cjk-han-zh", "sys-cjk-hangul", "sys-thai", "sys-hebrew", "sys-symbols", "sys-symbols-2"]
        );
        assert_eq!(
            keys(HanOrder::Chinese),
            ["sys-cjk-han-zh", "sys-cjk-han-ja", "sys-cjk-hangul", "sys-thai", "sys-hebrew", "sys-symbols", "sys-symbols-2"]
        );
        assert_eq!(HanOrder::of(Language::Ja), HanOrder::Japanese);
        for l in [Language::En, Language::Zh, Language::Ko, Language::Ru, Language::PtBr, Language::De, Language::Cs] {
            assert_eq!(HanOrder::of(l), HanOrder::Chinese, "{l:?} shares the default order (no font rebuild)");
        }
    }

    #[test]
    fn fallback_faces_load_each_file_once() {
        // The region-merged Noto Sans CJK .ttc serves Japanese, Chinese and Hangul; it must be loaded
        // once, not once per script (tens of MB each).
        for language in [Language::En, Language::Ja] {
            let fonts = font_definitions_for_language(language);
            let present: Vec<&Arc<FontData>> =
                fallback_faces(HanOrder::of(language)).into_iter().filter_map(|(k, _)| fonts.font_data.get(k)).collect();
            for (i, a) in present.iter().enumerate() {
                for b in present.iter().skip(i + 1) {
                    assert!(a.font != b.font, "the same font file is loaded for two fallback scripts");
                }
            }
        }
    }

    #[test]
    fn fallback_covers_its_script() {
        // Real render check, per script: the proportional family (what cells and the UI use) must
        // resolve a sample string to a real glyph, not the tofu replacement char. Skips a script
        // whose face is absent (a minimal machine) and fails if a face is present but not wired in.
        let cases: [(&str, Vec<(String, u32)>, &str); 7] = [
            ("sys-cjk-han-ja", cjk_han_japanese(), "カテゴリ"),
            ("sys-cjk-han-zh", cjk_han_simplified(), "页面布局 客户端配置"),
            ("sys-cjk-hangul", cjk_hangul(), "한글"),
            ("sys-thai", thai(), "ทดสอบ"),
            ("sys-hebrew", hebrew(), "עברית"),
            ("ui", candidates(UI), "Русский"),
            // Czech interface labels: every Czech accented letter, in both cases.
            ("ui", candidates(UI), "Příliš žluťoučký kůň úpěl ďábelské ódy ŘŠČŽÝÁÍÉÚŮĚŤĎŇÓ"),
        ];
        for language in [Language::En, Language::Ja] {
            let ctx = egui::Context::default();
            ctx.set_fonts(font_definitions_for_language(language));
            let mut out = ctx.run_ui(egui::RawInput::default(), |_ui| {});
            out.textures_delta.clear(); // nothing consumes the atlas in a headless test
            // `has_glyphs` is a false negative when the face that owns the script is also the face
            // that draws the replacement glyph (DejaVu Sans as the UI font owns Hebrew), so compare
            // the laid out glyphs with the tofu glyph itself instead.
            for family in [FontFamily::Proportional, FontFamily::Name(CELL.into())] {
                let font = FontId::new(14.0, family);
                let glyphs = |text: &str| {
                    let galley = ctx.fonts_mut(|f| f.layout_no_wrap(text.to_owned(), font.clone(), Color32::BLACK));
                    galley.rows.iter().flat_map(|r| r.glyphs.iter().filter(|g| g.chr != ' ').map(|g| g.uv_rect)).collect::<Vec<_>>()
                };
                let tofu = glyphs("\u{25FB}");
                for (key, cands, sample) in &cases {
                    if !cands.iter().any(|(p, _)| std::path::Path::new(p).exists()) {
                        continue; // no face for this script on this machine; nothing to assert
                    }
                    let drawn = glyphs(sample);
                    assert!(
                        !drawn.is_empty() && drawn.iter().all(|g| !tofu.contains(g)),
                        "{key} is present but {sample:?} still renders as tofu ({language:?}, {:?})",
                        font.family
                    );
                }
            }
        }
    }

    #[test]
    fn chromeos_font_layout_is_probed() {
        // #1762: Crostini mounts the host's fonts under /usr/share/fonts/chromeos, one folder per
        // family set; a script whose list misses it renders as tofu with the font installed.
        let probes = |cands: Vec<(String, u32)>, path: &str| cands.iter().any(|(p, _)| p == path);
        let cros = "/usr/share/fonts/chromeos";
        assert!(probes(thai(), &format!("{cros}/noto/NotoSansThai-Regular.ttf")));
        assert!(probes(hebrew(), &format!("{cros}/noto/NotoSansHebrew-Regular.ttf")));
        assert!(probes(cjk_han_japanese(), &format!("{cros}/notocjk/NotoSansCJK-Regular.ttc")));
        assert!(probes(cjk_han_simplified(), &format!("{cros}/notocjk/NotoSansCJK-Regular.ttc")));
        assert!(probes(cjk_hangul(), &format!("{cros}/notocjk/NotoSansCJK-Regular.ttc")));
        assert!(probes(symbols_more(), &format!("{cros}/noto/NotoSansSymbols2-Regular.ttf")));
        assert!(probes(candidates(UI), &format!("{cros}/noto/NotoSans-Regular.ttf")));
        assert!(probes(candidates(CELL), &format!("{cros}/crosextra/Carlito-Regular.ttf")));
    }

    #[test]
    fn unparseable_font_files_are_rejected_not_fatal() {
        // #226: epaint panics in `set_fonts` on a face it can't parse ("An offset was out of
        // bounds"). Garbage, a truncated real font and a bad collection index must all be refused.
        let real = FontDefinitions::default().font_data.values().next().map(|fd| fd.font.to_vec()).unwrap_or_default();
        assert!(font_parses(&real, 0), "egui's own font must parse");
        assert!(!font_parses(b"", 0));
        assert!(!font_parses(&[0xAB; 64], 0));
        assert!(!font_parses(real.get(..20).unwrap_or_default(), 0), "a truncated font must be refused");
        assert!(!font_parses(&real, 3), "a single-face file has no face 3");

        // A bad face that slipped into the definitions is dropped (key and family entries), and the
        // context builds its fonts without panicking.
        let mut fonts = font_definitions();
        fonts.font_data.insert("sys-hebrew".into(), Arc::new(FontData::from_owned(vec![0, 1, 0, 0, 0, 0xFF, 0, 0])));
        for chain in fonts.families.values_mut() {
            chain.push("sys-hebrew".into());
        }
        drop_unparseable_fonts(&mut fonts);
        assert!(!fonts.font_data.contains_key("sys-hebrew"));
        assert!(fonts.families.values().all(|c| !c.iter().any(|k| k == "sys-hebrew")));
        let ctx = egui::Context::default();
        ctx.set_fonts(fonts);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.label("Hebrew עברית");
        });
        out.textures_delta.clear(); // nothing consumes the atlas in a headless test
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn try_load_skips_a_broken_candidate() {
        // A candidate that exists but is not a readable font must not win over a good one behind it.
        let dir = std::env::temp_dir().join(format!("gridcraft-font-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let bad = dir.join("broken.ttf");
        let good = dir.join("good.ttf");
        let real = FontDefinitions::default().font_data.values().next().map(|fd| fd.font.to_vec()).unwrap_or_default();
        let _ = std::fs::write(&bad, real.get(..40).unwrap_or_default());
        let _ = std::fs::write(&good, &real);
        let (bad_s, good_s) = (bad.to_string_lossy().into_owned(), good.to_string_lossy().into_owned());
        assert!(try_load(&[(bad_s.as_str(), 0)]).is_none());
        let loaded = try_load(&[(bad_s.as_str(), 0), (good_s.as_str(), 0)]);
        assert_eq!(loaded.map(|fd| fd.font.len()), Some(real.len()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
