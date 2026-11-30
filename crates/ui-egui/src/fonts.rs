//! The fonts installed on the machine, so the font list can offer them and cells can render with
//! them (#4).
//!
//! egui has no font discovery of its own and panics when asked for a family that was never bound
//! to font data. So we do both halves: scan the platform's font folders for family names (a read
//! of each font file's `name` table — damaged or unreadable files yield nothing, never a panic),
//! and bind the files a workbook actually uses into the families
//! [`theme::font_definitions`](crate::theme::font_definitions) assembles.
//!
//! Native only: on wasm there are no system fonts, every function here reports "nothing", and the
//! font list is the standard [`crate::ribbon::FONTS`] set.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::OnceLock;

/// A font file is skipped by the scan past this size: a catalog only needs each face's name, and a
/// damaged or enormous file must not turn startup into a long read.
#[cfg(not(target_arch = "wasm32"))]
const MAX_FONT_FILE: u64 = 64 << 20;

/// One face of one installed font file.
#[derive(Clone, Debug)]
pub struct Face {
    /// Typographic family name, e.g. `"Segoe UI"`.
    pub family: String,
    /// The file the face lives in.
    pub path: PathBuf,
    /// Face index within the file (collections hold several, e.g. a family's Regular and Bold).
    pub index: u32,
    /// Weight implied by the face's style name (400 = regular).
    pub weight: f32,
    /// Whether the style name reads as italic or oblique.
    pub italic: bool,
}

/// The font folders of the platform (the system's and the user's). Empty on wasm.
pub fn system_font_dirs() -> Vec<PathBuf> {
    #[cfg(target_arch = "wasm32")]
    {
        Vec::new()
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let mut dirs: Vec<PathBuf> = Vec::new();
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from);
        if cfg!(target_os = "macos") {
            dirs.extend(["/System/Library/Fonts", "/System/Library/Fonts/Supplemental", "/Library/Fonts"].map(Into::into));
            if let Some(h) = &home {
                dirs.push(h.join("Library/Fonts"));
            }
        } else if cfg!(windows) {
            let root = std::env::var_os("WINDIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("C:\\Windows"));
            dirs.push(root.join("Fonts"));
            if let Some(l) = std::env::var_os("LOCALAPPDATA") {
                dirs.push(PathBuf::from(l).join("Microsoft\\Windows\\Fonts"));
            }
        } else {
            dirs.extend(["/usr/share/fonts", "/usr/local/share/fonts", "/usr/share/fonts/TTF"].map(Into::into));
            if let Some(h) = &home {
                dirs.push(h.join(".fonts"));
                dirs.push(h.join(".local/share/fonts"));
            }
        }
        dirs
    }
}

/// Weight implied by a style name (`"Bold"` → 700, `"Light"` → 300).
#[cfg(not(target_arch = "wasm32"))]
fn style_weight(style: &str) -> f32 {
    let s: String = style.chars().filter(|c| c.is_alphanumeric()).flat_map(|c| c.to_lowercase()).collect();
    const TABLE: &[(&str, f32)] = &[
        ("hairline", 100.0),
        ("thin", 100.0),
        ("extralight", 200.0),
        ("ultralight", 200.0),
        ("light", 300.0),
        ("medium", 500.0),
        ("demibold", 600.0),
        ("semibold", 600.0),
        ("extrabold", 800.0),
        ("ultrabold", 800.0),
        ("bold", 700.0),
        ("black", 900.0),
        ("heavy", 900.0),
    ];
    TABLE.iter().find(|(k, _)| s.contains(k)).map(|(_, w)| *w).unwrap_or(400.0)
}

/// Whether a style name reads as italic or oblique.
#[cfg(not(target_arch = "wasm32"))]
fn style_italic(style: &str) -> bool {
    let s: String = style.chars().filter(|c| c.is_alphanumeric()).flat_map(|c| c.to_lowercase()).collect();
    s.contains("italic") || s.contains("oblique")
}

/// Every face in `data` as `(index, family, style)`. Damaged data yields nothing, never a panic.
#[cfg(not(target_arch = "wasm32"))]
fn file_faces(data: &[u8]) -> Vec<(u32, String, String)> {
    use skrifa::raw::FileRef;
    use skrifa::{MetadataProvider, string::StringId};
    let count = match FileRef::new(data) {
        Ok(FileRef::Font(_)) => 1,
        Ok(FileRef::Collection(c)) => c.len(),
        Err(_) => return Vec::new(),
    };
    let name = |f: &skrifa::FontRef<'_>, ids: &[StringId]| -> Option<String> {
        ids.iter().find_map(|id| f.localized_strings(*id).english_or_first().map(|s| s.to_string()).filter(|s| !s.is_empty()))
    };
    (0..count)
        .filter_map(|i| {
            let f = skrifa::FontRef::from_index(data, i).ok()?;
            let family = name(&f, &[StringId::TYPOGRAPHIC_FAMILY_NAME, StringId::FAMILY_NAME])?;
            let style = name(&f, &[StringId::TYPOGRAPHIC_SUBFAMILY_NAME, StringId::SUBFAMILY_NAME]).unwrap_or_else(|| "Regular".into());
            Some((i, family, style))
        })
        .collect()
}

/// Catalog every face under `dirs`, recursing into subfolders. A folder reached twice (through a
/// symlink) is read once, so a link back to a parent ends the walk.
#[cfg(not(target_arch = "wasm32"))]
pub fn scan_dirs(dirs: &[PathBuf]) -> Vec<Face> {
    let mut out: Vec<Face> = Vec::new();
    let mut stack: Vec<PathBuf> = dirs.to_vec();
    let mut seen_dirs: HashSet<PathBuf> = HashSet::new();
    while let Some(dir) = stack.pop() {
        let key = std::fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
        if !seen_dirs.insert(key) {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            let is_font =
                path.extension().and_then(|e| e.to_str()).is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "ttf" | "otf" | "ttc" | "otc"));
            if !is_font || std::fs::metadata(&path).map(|m| m.len() > MAX_FONT_FILE).unwrap_or(true) {
                continue;
            }
            let Ok(data) = std::fs::read(&path) else { continue };
            for (index, family, style) in file_faces(&data) {
                out.push(Face { family, path: path.clone(), index, weight: style_weight(&style), italic: style_italic(&style) });
            }
        }
    }
    out
}

#[cfg(target_arch = "wasm32")]
pub fn scan_dirs(_dirs: &[PathBuf]) -> Vec<Face> {
    Vec::new()
}

static CATALOG: OnceLock<Vec<Face>> = OnceLock::new();

/// The catalog of installed faces, scanned on first use. Blocks until the scan finishes.
pub fn catalog() -> &'static [Face] {
    CATALOG.get_or_init(|| scan_dirs(&system_font_dirs()))
}

/// The catalog if the scan has finished, else `None` — never blocks, for use while painting.
fn catalog_now() -> Option<&'static [Face]> {
    CATALOG.get().map(Vec::as_slice)
}

/// Start cataloging the installed fonts on a background thread, so the first frame doesn't wait for
/// it. A no-op on wasm and after the scan has started.
pub fn start_scan() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        #[cfg(not(target_arch = "wasm32"))]
        if CATALOG.get().is_none() {
            // A failed spawn leaves the scan to the first blocking lookup.
            let _ = std::thread::Builder::new().name("font-scan".into()).spawn(|| {
                catalog();
            });
        }
    });
}

/// Whether the background scan has finished.
pub fn scan_done() -> bool {
    CATALOG.get().is_some()
}

/// The faces of one installed family, regular-weight first (the order roles pick from).
pub fn faces_of(family: &str) -> Vec<Face> {
    let Some(cat) = catalog_now() else { return Vec::new() };
    let mut v: Vec<Face> = cat.iter().filter(|f| f.family.eq_ignore_ascii_case(family)).cloned().collect();
    v.sort_by(|a, b| a.weight.total_cmp(&b.weight).then(a.italic.cmp(&b.italic)).then(a.index.cmp(&b.index)));
    v
}

/// The subset of `names` that is installed, sorted and deduped. These are the families whose files
/// get bound for a workbook.
pub fn installed_among(names: &[String]) -> Vec<String> {
    let Some(cat) = catalog_now() else { return Vec::new() };
    let mut out: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for wanted in names {
        if !seen.insert(wanted.to_lowercase()) {
            continue;
        }
        if let Some(f) = cat.iter().find(|f| f.family.eq_ignore_ascii_case(wanted)) {
            out.push(f.family.clone());
        }
    }
    out.sort_by_key(|a| a.to_lowercase());
    out
}

/// The font list a combo box shows: the standard [`crate::ribbon::FONTS`] names first (what Excel
/// offers, and what we substitute), then every other installed family A–Z. Never blocks: until the
/// background scan finishes it returns just the standard names.
pub fn families() -> Vec<String> {
    let mut out: Vec<String> = crate::ribbon::FONTS.iter().map(|s| s.to_string()).collect();
    let mut seen: HashSet<String> = out.iter().map(|s| s.to_lowercase()).collect();
    // Fonts the host uploaded come right after the standard names.
    for (family, _) in uploaded() {
        if seen.insert(family.to_lowercase()) {
            out.push(family);
        }
    }
    let Some(cat) = catalog_now() else { return out };
    let mut installed: Vec<String> = cat.iter().map(|f| f.family.clone()).collect();
    installed.sort_by_key(|a| a.to_lowercase());
    installed.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    for f in installed {
        if seen.insert(f.to_lowercase()) {
            out.push(f);
        }
    }
    out
}

/// The egui family name for one role of one family: `fnt:{family}:{b|n}{i|n}`.
pub fn role_key(family: &str, bold: bool, italic: bool) -> String {
    format!("fnt:{family}:{}{}", if bold { 'b' } else { 'n' }, if italic { 'i' } else { 'n' })
}

/// The face to use for a role, or `None` when the family has no faces. Missing bold/italic faces
/// fall back to the family's regular face, so every bound role has data behind it.
fn pick_face(faces: &[Face], bold: bool, italic: bool) -> Option<&Face> {
    let regular = || faces.iter().find(|f| !f.italic && (f.weight - 400.0).abs() < 1.0);
    let exact = |wanted_bold: bool, wanted_italic: bool| {
        faces.iter().find(|f| f.italic == wanted_italic && if wanted_bold { f.weight >= 600.0 } else { f.weight < 600.0 })
    };
    (match (bold, italic) {
        (true, true) => exact(true, true).or_else(|| exact(true, false)).or_else(|| exact(false, true)),
        (true, false) => exact(true, false),
        (false, true) => exact(false, true),
        (false, false) => None,
    })
    .or_else(regular)
    .or_else(|| faces.first())
}

/// A stable key for a face's font data, unique per file/index within the process.
fn face_key(family: &str, face: &Face) -> String {
    let file = face.path.file_name().and_then(|s| s.to_str()).unwrap_or("font");
    format!("fnt-src:{family}:{file}:{}", face.index)
}

/// Bind one installed family's faces into `fonts`, one egui family per cell role, and return the
/// role keys that are now bound. A role with no exact face chains to the family's regular face, so
/// no role is ever left pointing at missing data (egui panics on that). A family with no faces
/// binds nothing.
///
/// Each role's chain ends with egui's default proportional fonts, so glyphs the installed font
/// lacks (emoji, a stray script) still render.
pub fn bind_faces(fonts: &mut egui::FontDefinitions, family: &str, faces: &[Face]) -> Vec<String> {
    if faces.is_empty() {
        return Vec::new();
    }
    let base: Vec<String> = fonts.families.get(&egui::FontFamily::Proportional).cloned().unwrap_or_default();
    let mut bound: Vec<String> = Vec::new();
    for (bold, italic) in [(false, false), (true, false), (false, true), (true, true)] {
        let Some(primary) = pick_face(faces, bold, italic) else { continue };
        let mut chain: Vec<String> = Vec::new();
        for face in [Some(primary), pick_face(faces, false, false)] {
            let Some(face) = face else { continue };
            let key = face_key(family, face);
            if chain.contains(&key) {
                continue;
            }
            let Ok(bytes) = std::fs::read(&face.path) else { continue };
            let mut fd = egui::FontData::from_owned(bytes);
            fd.index = face.index;
            fonts.font_data.entry(key.clone()).or_insert_with(|| std::sync::Arc::new(fd));
            chain.push(key);
        }
        if chain.is_empty() {
            continue;
        }
        chain.extend(base.iter().cloned());
        let role = role_key(family, bold, italic);
        fonts.families.insert(egui::FontFamily::Name(role.clone().into()), chain);
        bound.push(role);
    }
    bound
}

/// Bind every installed face of `family` (see [`bind_faces`]).
pub fn bind_family(fonts: &mut egui::FontDefinitions, family: &str) -> Vec<String> {
    bind_faces(fonts, family, &faces_of(family))
}

/// The egui family name for one role of an embedded Office-compatible family:
/// `office:{family}:{b|n}{i|n}`. A prefix of its own, so no installed font can collide with it.
pub fn office_role_key(family: &str, bold: bool, italic: bool) -> String {
    format!("office:{family}:{}{}", if bold { 'b' } else { 'n' }, if italic { 'i' } else { 'n' })
}

/// The embedded family a document font name is drawn with: the Office-compatible face the server's
/// PDF renderer uses for it. The name is matched exactly and case-insensitively against one list
/// (the same one the viewer and the render worker use): Calibri, Aptos and Segoe UI give Carlito;
/// Cambria, Constantia, Palatino (Linotype), Book Antiqua, Georgia and Garamond give Caladea; Arial, Arial Narrow, Helvetica and Helvetica Neue give Liberation Sans; Times and Times
/// New Roman give Liberation Serif; Courier, Courier New, Consolas and Lucida Console give Liberation Mono; the
/// Korean document names give NanumGothic (gothic), NanumMyeongjo (Batang, Gungsuh, Myeongjo),
/// NanumGothicCoding (the fixed-width Gulim/Dotum/Batang/Gungsuh "che" names) or Black Han Sans
/// (the HY headline names); NanumGothic, NanumMyeongjo, NanumGothicCoding, Black Han Sans,
/// Pretendard, Noto Sans KR, Noto Serif KR and Gowun Batang give themselves; Inter gives Inter (not embedded here: the caller falls
/// back to Carlito). Every other name gives Carlito, and Hangul in any of them falls back to
/// NanumGothic.
pub fn office_family(name: &str) -> &'static str {
    match name.trim().to_lowercase().as_str() {
        "cambria" | "constantia" | "palatino" | "palatino linotype" | "book antiqua" | "georgia" | "garamond" => "Caladea",
        "arial" | "arial narrow" | "helvetica" | "helvetica neue" => "Liberation Sans",
        "times" | "times new roman" => "Liberation Serif",
        "courier" | "courier new" | "consolas" | "lucida console" => "Liberation Mono",
        "inter" => "Inter",
        "바탕" | "batang" | "궁서" | "gungsuh" | "함초롬바탕" | "hcr batang" | "나눔명조" | "nanummyeongjo" | "hy신명조" | "hysinmyeongjo-medium" | "hy견명조"
        | "hymyeongjo-extra" | "한컴바탕" => "NanumMyeongjo",
        "굴림체" | "gulimche" | "돋움체" | "dotumche" | "바탕체" | "batangche" | "궁서체" | "gungsuhche" | "nanumgothiccoding" | "나눔고딕코딩" => "NanumGothicCoding",
        "hy헤드라인m" | "hyheadline-medium" | "hy견고딕" | "hygothic-extra" | "black han sans" | "검은고딕" => "Black Han Sans",
        "pretendard" => "Pretendard",
        "noto sans kr" => "Noto Sans KR",
        "noto serif kr" => "Noto Serif KR",
        "gowun batang" | "고운바탕" => "Gowun Batang",
        "맑은 고딕"
        | "malgun gothic"
        | "굴림"
        | "gulim"
        | "새굴림"
        | "new gulim"
        | "돋움"
        | "dotum"
        | "함초롬돋움"
        | "hcr dotum"
        | "나눔고딕"
        | "nanumgothic"
        | "hy중고딕"
        | "hygothic-medium"
        | "noto sans cjk kr"
        | "apple sd gothic neo" => "NanumGothic",
        _ => "Carlito",
    }
}

/// Is `family` (an [`office_family`] answer) one of the embedded Korean faces?
pub fn is_korean_family(family: &str) -> bool {
    matches!(family, "NanumGothic" | "NanumMyeongjo" | "NanumGothicCoding" | "Black Han Sans" | "Pretendard" | "Noto Sans KR" | "Noto Serif KR" | "Gowun Batang")
}

/// How a font family is shown: its Korean name from `names` (`(English, Korean)`) when the
/// interface is Korean and the font has one, else the family as stored. The stored name never changes.
pub fn display_font_name(names: &[(String, String)], family: &str, korean_ui: bool) -> String {
    if !korean_ui {
        return family.to_string();
    }
    names.iter().find(|(e, _)| e.eq_ignore_ascii_case(family)).map_or_else(|| family.to_string(), |(_, k)| k.clone())
}

/// The font list of the PPM build (`ppm-host`): only the embedded families whose file draws Hangul
/// (`hangul`), then the fonts the host uploaded, each part sorted A–Z by the name shown (`label`),
/// then `current` on top when it isn't among them, so the selection stays visible. The English-only
/// Office names (Calibri, Arial, Aptos…) are not offered; documents that use them still draw.
pub fn host_font_names(hangul: &[String], uploaded: &[String], current: &str, label: &dyn Fn(&str) -> String) -> Vec<String> {
    let sorted = |names: &[String]| {
        let mut v = names.to_vec();
        v.sort_by_key(|n| label(n).to_lowercase());
        v
    };
    let mut out: Vec<String> = Vec::new();
    for name in sorted(hangul).into_iter().chain(sorted(uploaded)) {
        if !out.iter().any(|o| o.eq_ignore_ascii_case(&name)) {
            out.push(name);
        }
    }
    // Compared by the name shown too, so a document that stores 나눔고딕 doesn't add a second line
    // next to NanumGothic in the Korean interface.
    let shown = label(current);
    if !current.trim().is_empty() && !out.iter().any(|o| o.eq_ignore_ascii_case(current) || label(o).eq_ignore_ascii_case(&shown)) {
        out.insert(0, current.to_string());
    }
    out
}

/// Bind one embedded family's faces (`(style, bytes)`: Regular, Bold, Italic, Bold Italic) into
/// `fonts`, one egui family per cell role, and return the role keys that are now bound. A style the
/// family lacks uses its Regular face. Each chain ends with `base` (egui's defaults) and `tail`
/// (the Korean face), so a glyph the face lacks (Hangul, emoji) still draws. A family with no
/// Regular face binds nothing.
pub fn bind_embedded(
    fonts: &mut egui::FontDefinitions,
    family: &str,
    faces: &[(&str, &'static [u8])],
    base: &[String],
    tail: &[String],
) -> Vec<String> {
    let Some(regular) = faces.iter().find(|(style, _)| *style == "Regular") else { return Vec::new() };
    let mut bound = Vec::new();
    for (bold, italic) in [(false, false), (true, false), (false, true), (true, true)] {
        let style = match (bold, italic) {
            (false, false) => "Regular",
            (true, false) => "Bold",
            (false, true) => "Italic",
            (true, true) => "Bold Italic",
        };
        let face = faces.iter().find(|(s, _)| *s == style).unwrap_or(regular);
        let key = format!("office-src:{family}:{}", face.0);
        fonts.font_data.entry(key.clone()).or_insert_with(|| std::sync::Arc::new(egui::FontData::from_static(face.1)));
        let role = office_role_key(family, bold, italic);
        let chain: Vec<String> = std::iter::once(key).chain(base.iter().cloned()).chain(tail.iter().cloned()).collect();
        fonts.families.insert(egui::FontFamily::Name(role.clone().into()), chain);
        bound.push(role);
    }
    bound
}

/// Fonts the host sent at run time (`gridcraft:add-fonts`): family name and font file bytes.
static UPLOADED: std::sync::Mutex<Vec<(String, std::sync::Arc<egui::FontData>)>> = std::sync::Mutex::new(Vec::new());

/// Bumped by every added font, so the app knows to rebuild its font set.
static UPLOADED_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The number of fonts added so far.
pub fn uploaded_generation() -> u64 {
    UPLOADED_GENERATION.load(std::sync::atomic::Ordering::Acquire)
}

fn uploaded() -> Vec<(String, std::sync::Arc<egui::FontData>)> {
    UPLOADED.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The families of the fonts the host uploaded, in the order they came.
pub fn uploaded_families() -> Vec<String> {
    uploaded().into_iter().map(|(family, _)| family).collect()
}

/// Is a font already added under `family`? Names compare without regard to case, as a workbook's
/// font names do. Asked before the bytes are copied, so a repeat costs nothing.
pub fn has_uploaded(family: &str) -> bool {
    let wanted = family.to_lowercase();
    UPLOADED.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|(f, _)| f.to_lowercase() == wanted)
}

/// The egui family name for one role of an uploaded family: `upl:{family lowercased}:{b|n}{i|n}`.
/// Lowercased, so a cell font that differs from the uploaded name only in case finds it (as a
/// browser's font matching would); a prefix of its own, so no installed font's key collides.
pub fn uploaded_role_key(family: &str, bold: bool, italic: bool) -> String {
    format!("upl:{}:{}{}", family.to_lowercase(), if bold { 'b' } else { 'n' }, if italic { 'i' } else { 'n' })
}

/// Keeps the font file `bytes` (one TrueType or OpenType face) as the family `family`, for the next
/// font set. A family already added (see [`has_uploaded`]) is left alone (`Ok`, nothing changes);
/// data egui can't read is refused, since epaint panics on it.
pub fn add_uploaded(family: &str, bytes: Vec<u8>) -> Result<(), String> {
    if family.trim().is_empty() {
        return Err("empty family name".into());
    }
    if has_uploaded(family) {
        return Ok(());
    }
    if !crate::theme::font_parses(&bytes, 0) {
        return Err("not a font file egui can read".into());
    }
    let mut all = UPLOADED.lock().unwrap_or_else(|e| e.into_inner());
    let wanted = family.to_lowercase();
    if all.iter().any(|(f, _)| f.to_lowercase() == wanted) {
        return Ok(());
    }
    all.push((family.to_string(), std::sync::Arc::new(egui::FontData::from_owned(bytes))));
    UPLOADED_GENERATION.fetch_add(1, std::sync::atomic::Ordering::Release);
    Ok(())
}

/// Bind every uploaded family into `fonts` under [`uploaded_role_key`], so an uploaded font wins
/// over an installed or embedded one of the same name, in any case (`cell_family` looks these keys
/// up first). One face serves all four roles; each chain ends with
/// `base` and `tail` (egui's defaults, the Korean face), so glyphs it lacks still draw. Returns the
/// role keys now bound.
pub fn bind_uploaded(fonts: &mut egui::FontDefinitions, base: &[String], tail: &[String]) -> Vec<String> {
    let mut bound = Vec::new();
    for (family, data) in uploaded() {
        let key = format!("upload-src:{family}");
        // Shared with the registry: a rebuild of the font set copies nothing.
        fonts.font_data.insert(key.clone(), data);
        for (bold, italic) in [(false, false), (true, false), (false, true), (true, true)] {
            let role = uploaded_role_key(&family, bold, italic);
            let chain: Vec<String> = std::iter::once(key.clone()).chain(base.iter().cloned()).chain(tail.iter().cloned()).collect();
            fonts.families.insert(egui::FontFamily::Name(role.clone().into()), chain);
            bound.push(role);
        }
    }
    bound
}

/// Faces of the Office-compatible set fetched at run time (a build that leaves the set out, see
/// `build.rs`): family, style (`Regular`, `Bold`, `Italic`, `Bold Italic`) and the font data.
static LAZY: std::sync::Mutex<Vec<(String, String, std::sync::Arc<egui::FontData>)>> = std::sync::Mutex::new(Vec::new());

/// Families a cell asked for that the web app hasn't fetched yet, and every family ever asked for
/// (so each is fetched once, also when the fetch fails).
static LAZY_WANTED: std::sync::Mutex<(Vec<String>, Vec<String>)> = std::sync::Mutex::new((Vec::new(), Vec::new()));

/// Note that a cell names `family`, one the build left out. The first call for a family queues it
/// for [`take_wanted`]; later ones do nothing.
pub fn want_lazy(family: &str) {
    let mut w = LAZY_WANTED.lock().unwrap_or_else(|e| e.into_inner());
    if !w.1.iter().any(|f| f == family) {
        w.1.push(family.to_string());
        w.0.push(family.to_string());
    }
}

/// The families queued by [`want_lazy`] since the last call. The web app fetches their faces and
/// hands them to [`add_lazy`].
pub fn take_wanted() -> Vec<String> {
    std::mem::take(&mut LAZY_WANTED.lock().unwrap_or_else(|e| e.into_inner()).0)
}

/// Keeps the fetched `faces` (`(style, font file bytes)`) of `family` for the next font set and
/// returns how many were taken. Data egui can't read is skipped (epaint panics on it), and so is a
/// style the family already has. The font set is rebuilt once, when at least one face was taken.
pub fn add_lazy(family: &str, faces: Vec<(String, Vec<u8>)>) -> usize {
    let mut taken = 0;
    {
        let mut all = LAZY.lock().unwrap_or_else(|e| e.into_inner());
        for (style, bytes) in faces {
            if all.iter().any(|(f, s, _)| f == family && *s == style) || !crate::theme::font_parses(&bytes, 0) {
                continue;
            }
            all.push((family.to_string(), style, std::sync::Arc::new(egui::FontData::from_owned(bytes))));
            taken += 1;
        }
    }
    if taken > 0 {
        UPLOADED_GENERATION.fetch_add(1, std::sync::atomic::Ordering::Release);
    }
    taken
}

/// Bind the fetched families as [`bind_embedded`] binds the embedded ones: the same role keys
/// ([`office_role_key`]), so a cell finds them exactly as in a build that embeds the set. `base_of`
/// gives a family's default chain (the monospaced families use the monospaced defaults). A family
/// whose Regular face hasn't arrived binds nothing.
pub fn bind_lazy(fonts: &mut egui::FontDefinitions, base_of: &dyn Fn(&str) -> Vec<String>, tail: &[String]) -> Vec<String> {
    let all = LAZY.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let mut families: Vec<&str> = Vec::new();
    for (family, _, _) in &all {
        if !families.contains(&family.as_str()) {
            families.push(family);
        }
    }
    let mut bound = Vec::new();
    for family in families {
        let faces: Vec<&(String, String, std::sync::Arc<egui::FontData>)> = all.iter().filter(|(f, _, _)| f == family).collect();
        let Some(regular) = faces.iter().find(|(_, style, _)| style == "Regular") else { continue };
        let base = base_of(family);
        for (bold, italic) in [(false, false), (true, false), (false, true), (true, true)] {
            let style = match (bold, italic) {
                (false, false) => "Regular",
                (true, false) => "Bold",
                (false, true) => "Italic",
                (true, true) => "Bold Italic",
            };
            let face = faces.iter().find(|(_, s, _)| s == style).unwrap_or(regular);
            let key = format!("office-src:{family}:{}", face.1);
            // Shared with the registry: a rebuild of the font set copies nothing.
            fonts.font_data.entry(key.clone()).or_insert_with(|| face.2.clone());
            let role = office_role_key(family, bold, italic);
            let chain: Vec<String> = std::iter::once(key).chain(base.iter().cloned()).chain(tail.iter().cloned()).collect();
            fonts.families.insert(egui::FontFamily::Name(role.clone().into()), chain);
            bound.push(role);
        }
    }
    bound
}

/// The role families currently bound to font data. `cell_family` consults this, so it never names a
/// family egui hasn't been given.
static BOUND: OnceLock<std::sync::RwLock<HashSet<String>>> = OnceLock::new();

fn bound() -> &'static std::sync::RwLock<HashSet<String>> {
    BOUND.get_or_init(|| std::sync::RwLock::new(HashSet::new()))
}

/// Bumped by every [`set_bound`], so a cache of answers that depend on the bound set can tell it is stale.
static BOUND_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The number of times the bound set has been replaced.
pub fn bound_generation() -> u64 {
    BOUND_GENERATION.load(std::sync::atomic::Ordering::Acquire)
}

/// Record the role families a freshly built [`egui::FontDefinitions`] bound.
pub fn set_bound(keys: impl IntoIterator<Item = String>) {
    *bound().write().unwrap_or_else(|e| e.into_inner()) = keys.into_iter().collect();
    BOUND_GENERATION.fetch_add(1, std::sync::atomic::Ordering::Release);
}

/// Is this exact role family bound to font data?
pub fn is_bound(role: &str) -> bool {
    bound().read().unwrap_or_else(|e| e.into_inner()).contains(role)
}

/// Serializes tests that mutate the process-wide bound-family registry.
#[cfg(test)]
pub(crate) static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn style_names_map_to_weight_and_slant() {
        assert_eq!(style_weight("Bold"), 700.0);
        assert_eq!(style_weight("SemiBold Italic"), 600.0);
        assert_eq!(style_weight("Regular"), 400.0);
        assert_eq!(style_weight("Light Oblique"), 300.0);
        assert!(style_italic("Bold Italic") && style_italic("Oblique"));
        assert!(!style_italic("Bold"));
        // The weight table is checked in order, so "extralight" wins over "light".
        assert_eq!(style_weight("ExtraLight"), 200.0);
    }

    #[test]
    fn role_keys_are_stable_and_distinct() {
        assert_eq!(role_key("Segoe UI", false, false), "fnt:Segoe UI:nn");
        assert_eq!(role_key("Segoe UI", true, false), "fnt:Segoe UI:bn");
        assert_eq!(role_key("Segoe UI", false, true), "fnt:Segoe UI:ni");
        assert_eq!(role_key("Segoe UI", true, true), "fnt:Segoe UI:bi");
    }

    #[test]
    fn nothing_is_bound_until_font_definitions_says_so() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // A role key is only safe to name after font_definitions bound it.
        let k = role_key("Some Installed Font", true, false);
        assert!(!is_bound(&k));
        set_bound([k.clone()]);
        assert!(is_bound(&k));
        set_bound([]);
        assert!(!is_bound(&k));
    }

    #[test]
    fn damaged_or_non_font_files_contribute_nothing() {
        assert!(file_faces(b"ttcf\x00\x01\x00\x00\xff\xff\xff\xff").is_empty());
        assert!(file_faces(b"not a font at all").is_empty());
        assert!(file_faces(&[]).is_empty());
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn the_scan_catalogs_fonts_and_reads_each_folder_once() {
        let dir = std::env::temp_dir().join(format!("gridcraft-fonts-scan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Sub")).expect("temp dir");
        std::fs::write(dir.join("Ubuntu-Light.ttf"), epaint_default_fonts::UBUNTU_LIGHT).expect("write");
        std::fs::write(dir.join("damaged.ttf"), b"ttcf\x00\x01\x00\x00\xff\xff\xff\xff").expect("write");
        std::fs::write(dir.join("readme.txt"), b"not a font").expect("write");
        // The same folder listed twice (once through `Sub/..`) is read once.
        let faces = scan_dirs(&[dir.clone(), dir.join("Sub/..")]);
        let families: Vec<&str> = faces.iter().map(|f| f.family.as_str()).collect();
        assert_eq!(families, ["Ubuntu"], "one face, family read from the name table");
        assert_eq!(faces[0].weight, 300.0, "“Light” reads as weight 300");
        assert!(!faces[0].italic);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_back_to_a_parent_folder_ends_the_scan() {
        let dir = std::env::temp_dir().join(format!("gridcraft-fonts-loop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Sub")).expect("temp dir");
        std::fs::write(dir.join("Sub/Ubuntu-Light.ttf"), epaint_default_fonts::UBUNTU_LIGHT).expect("write");
        std::os::unix::fs::symlink(&dir, dir.join("Sub/loop")).expect("symlink");
        assert_eq!(scan_dirs(std::slice::from_ref(&dir)).len(), 1, "the loop doesn't multiply faces");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn binding_a_family_binds_all_four_roles_and_never_stores_missing_data() {
        let dir = std::env::temp_dir().join(format!("gridcraft-fonts-bind-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("Ubuntu-Light.ttf");
        std::fs::write(&path, epaint_default_fonts::UBUNTU_LIGHT).expect("write");
        let face = Face { family: "Ubuntu".into(), path, index: 0, weight: 300.0, italic: false };

        let mut fonts = egui::FontDefinitions::default();
        let bound = bind_faces(&mut fonts, "Ubuntu", std::slice::from_ref(&face));
        assert_eq!(bound.len(), 4, "regular, bold, italic and bold-italic roles");
        for key in &bound {
            let chain = fonts.families.get(&egui::FontFamily::Name(key.as_str().into())).expect("role family");
            assert!(chain.iter().all(|k| fonts.font_data.contains_key(k)), "every chained key has data");
        }
        // A family with no faces binds nothing and never touches the map.
        assert!(bind_faces(&mut fonts, "No Such Font", &[]).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_uploaded_font_joins_the_list_and_the_roles_once() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let family = "Upload Test Family";
        let before = uploaded_generation();
        assert!(add_uploaded(family, vec![0xAB; 64]).is_err(), "garbage is refused");
        assert!(add_uploaded("  ", epaint_default_fonts::UBUNTU_LIGHT.to_vec()).is_err(), "a name is needed");
        assert_eq!(uploaded_generation(), before, "a refusal changes nothing");

        assert!(add_uploaded(family, epaint_default_fonts::UBUNTU_LIGHT.to_vec()).is_ok());
        assert_eq!(uploaded_generation(), before + 1);
        assert!(add_uploaded(family, epaint_default_fonts::UBUNTU_LIGHT.to_vec()).is_ok(), "sent again: kept once");
        assert!(add_uploaded(&family.to_uppercase(), epaint_default_fonts::UBUNTU_LIGHT.to_vec()).is_ok(), "case doesn't make a new family");
        assert_eq!(uploaded_generation(), before + 1, "a repeat installs nothing");
        assert!(has_uploaded("upload test FAMILY"));
        assert!(uploaded_families().iter().any(|f| f == family), "the ribbon list can offer it");
        assert!(families().iter().any(|f| f == family), "the font list offers it");

        let mut fonts = egui::FontDefinitions::default();
        let base: Vec<String> = fonts.families.get(&egui::FontFamily::Proportional).cloned().unwrap_or_default();
        let roles = bind_uploaded(&mut fonts, &base, &[]);
        let want: Vec<String> =
            [(false, false), (true, false), (false, true), (true, true)].iter().map(|(b, i)| uploaded_role_key(family, *b, *i)).collect();
        for role in &want {
            assert!(roles.contains(role), "{role} is bound");
            let chain = &fonts.families[&egui::FontFamily::Name(role.as_str().into())];
            assert!(chain.iter().all(|k| fonts.font_data.contains_key(k)), "{role} has data behind every key");
        }
        // A cell font that differs only in case gets the same role.
        assert_eq!(uploaded_role_key("Upload TEST family", true, false), want[1]);
        let set = crate::theme::font_definitions_with(crate::i18n::Language::Ko, &[]);
        assert!(set.families.contains_key(&egui::FontFamily::Name(want[0].as_str().into())));
        assert!(is_bound(&want[0]), "cell_family may name it");
        assert_eq!(
            crate::theme::cell_family("UPLOAD test family", false, false),
            egui::FontFamily::Name(want[0].as_str().into()),
            "a cell font differing only in case finds the upload"
        );
        egui::Context::default().set_fonts(set);
    }

    #[test]
    fn the_ribbon_font_list_follows_fonts_added_after_it_was_first_drawn() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let family = "Ribbon Late Family";
        assert!(!crate::ribbon::font_names().iter().any(|f| f == family));
        assert!(add_uploaded(family, epaint_default_fonts::UBUNTU_LIGHT.to_vec()).is_ok());
        let names = crate::ribbon::font_names();
        assert!(names.iter().any(|f| f == family), "offered on the next draw");
        assert!(names.iter().any(|f| f == "Calibri"), "the standard names stay");
        assert!(add_uploaded("calibri", epaint_default_fonts::UBUNTU_LIGHT.to_vec()).is_ok());
        let names = crate::ribbon::font_names();
        assert_eq!(names.iter().filter(|f| f.eq_ignore_ascii_case("calibri")).count(), 1, "no second Calibri");
    }

    #[test]
    fn the_host_font_menu_lists_hangul_families_uploads_and_the_current_font() {
        let same = |n: &str| n.to_string();
        let hangul = ["Pretendard".to_string(), "NanumGothic".to_string()];
        let uploaded = ["Zed Sans".to_string(), "Company Sans".to_string(), "pretendard".to_string()];
        assert_eq!(host_font_names(&hangul, &uploaded, "NanumGothic", &same), ["NanumGothic", "Pretendard", "Company Sans", "Zed Sans"]);
        // The selection stays visible even when it is an English-only name; Calibri etc. are not offered.
        assert_eq!(host_font_names(&hangul, &[], "Calibri", &same), ["Calibri", "NanumGothic", "Pretendard"]);
        assert_eq!(host_font_names(&hangul, &[], " ", &same), ["NanumGothic", "Pretendard"]);
        assert!(host_font_names(&[], &[], "", &same).is_empty());
        // Sorted by the name shown: in the Korean interface 나눔고딕 comes after the Latin Pretendard.
        let ko = |n: &str| if n == "NanumGothic" { "나눔고딕".to_string() } else { n.to_string() };
        assert_eq!(host_font_names(&hangul, &[], "", &ko), ["Pretendard", "NanumGothic"]);
        // A document that stores the Korean name finds its line, not a second one.
        assert_eq!(host_font_names(&hangul, &[], "나눔고딕", &ko), ["Pretendard", "NanumGothic"]);
    }

    #[test]
    fn the_host_menu_shows_korean_names_only_in_the_korean_interface() {
        let names = [("NanumGothic".to_string(), "나눔고딕".to_string())];
        assert_eq!(display_font_name(&names, "nanumgothic", true), "나눔고딕");
        assert_eq!(display_font_name(&names, "NanumGothic", false), "NanumGothic");
        assert_eq!(display_font_name(&names, "Pretendard", true), "Pretendard");
        // The Korean names also name the font in a document.
        assert_eq!(office_family("나눔고딕코딩"), "NanumGothicCoding");
        assert_eq!(office_family("검은고딕"), "Black Han Sans");
        assert_eq!(office_family("나눔고딕"), "NanumGothic");
        assert_eq!(office_family("나눔명조"), "NanumMyeongjo");
    }
}

#[cfg(test)]
mod lazy_tests {
    use super::*;

    /// Fetched faces bind under the embedded set's role keys, each style with its own face; a family
    /// without its Regular binds nothing, and unreadable data or a repeated style is not taken.
    #[test]
    fn fetched_faces_bind_like_the_embedded_set() {
        let regular = include_bytes!("../../../ppm/fonts-ko/fonts/carlito/Carlito-Regular.ttf").to_vec();
        let bold = include_bytes!("../../../ppm/fonts-ko/fonts/carlito/Carlito-Bold.ttf").to_vec();
        want_lazy("Carlito");
        want_lazy("Carlito");
        assert_eq!(take_wanted(), vec!["Carlito".to_string()]);
        assert!(take_wanted().is_empty(), "a family is queued once");
        let base_of = |_: &str| vec!["base".to_string()];
        let tail = vec!["tail".to_string()];
        assert_eq!(add_lazy("Carlito", vec![("Bold".into(), bold.clone()), ("Italic".into(), b"not a font".to_vec())]), 1);
        let mut fonts = egui::FontDefinitions::default();
        assert!(bind_lazy(&mut fonts, &base_of, &tail).iter().all(|k| !k.starts_with("office:Carlito:")), "no Regular yet: nothing bound");
        let before = uploaded_generation();
        assert_eq!(add_lazy("Carlito", vec![("Regular".into(), regular), ("Bold".into(), bold)]), 1, "the Bold is already there");
        assert_eq!(uploaded_generation(), before + 1, "one rebuild per family");
        let bound = bind_lazy(&mut fonts, &base_of, &tail);
        for (b, i, want) in [(false, false, "Regular"), (true, false, "Bold"), (false, true, "Regular"), (true, true, "Regular")] {
            let role = office_role_key("Carlito", b, i);
            assert!(bound.contains(&role));
            let chain = &fonts.families[&egui::FontFamily::Name(role.into())];
            assert_eq!(chain, &vec![format!("office-src:Carlito:{want}"), "base".to_string(), "tail".to_string()]);
            assert!(fonts.font_data.contains_key(&chain[0]));
        }
    }
}
