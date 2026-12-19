//! Filesystem model: listing, sorting, drives, known folders. No UI here.

use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub hidden: bool,
}

impl Entry {
    pub fn type_name(&self) -> String {
        type_label(&self.name, self.is_dir)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SortColumn {
    Name,
    Modified,
    Type,
    Extension,
    Size,
}

impl SortColumn {
    /// Columns shown in Details, in default order.
    pub const ALL: [SortColumn; 5] = [
        SortColumn::Name,
        SortColumn::Modified,
        SortColumn::Type,
        SortColumn::Extension,
        SortColumn::Size,
    ];

    pub fn label(self) -> &'static str {
        match self {
            SortColumn::Name => "Name",
            SortColumn::Modified => "Date modified",
            SortColumn::Type => "Type",
            SortColumn::Extension => "Extension",
            SortColumn::Size => "Size",
        }
    }
}

/// Column layout: column ids in display order (any column may be hidden).
/// ponytail: per-tab only; no persistence until users ask.
#[derive(Debug, Clone)]
pub struct Columns {
    pub order: Vec<SortColumn>,
    pub hidden: BTreeSet<SortColumn>,
    pub width_of: std::collections::HashMap<SortColumn, f32>,
}

impl Default for Columns {
    fn default() -> Self {
        Self {
            order: SortColumn::ALL.to_vec(),
            hidden: BTreeSet::new(),
            width_of: Default::default(),
        }
    }
}

impl Columns {
    /// Moves `col` one step toward the front (`true`) or back; no wrap.
    pub fn move_col(&mut self, col: SortColumn, forward: bool) {
        let Some(i) = self.order.iter().position(|&c| c == col) else {
            return;
        };
        let j = i.checked_add(if forward { 1 } else { usize::MAX });
        let Some(j) = j.filter(|&j| j < self.order.len()) else {
            return;
        };
        self.order.swap(i, j);
    }

    /// Moves `col` to `target`'s position (drag-rearrange in Details headers).
    /// No-op for same column, missing columns, or Name (pinned first, like Explorer).
    pub fn move_col_to(&mut self, col: SortColumn, target: SortColumn) {
        if col == target || col == SortColumn::Name || target == SortColumn::Name {
            return;
        }
        let (Some(from), Some(to)) = (
            self.order.iter().position(|&c| c == col),
            self.order.iter().position(|&c| c == target),
        ) else {
            return;
        };
        let c = self.order.remove(from);
        self.order.insert(to, c);
    }
    pub fn toggle_hidden(&mut self, col: SortColumn, on: bool) {
        if on {
            self.hidden.remove(&col);
        } else {
            self.hidden.insert(col);
        }
    }

    /// Explicit column width from header dragging; `None` means default/elastic.
    pub fn width(&self, col: SortColumn) -> Option<f32> {
        self.width_of.get(&col).copied()
    }

    /// Sets an explicit width, clamped to a usable range; Name uses it too
    /// (once set it stops stretching — see `columns()`).
    pub fn set_width(&mut self, col: SortColumn, w: f32) {
        self.width_of.insert(col, clamp_col_width(w));
    }

    /// Clears an explicit width: Name goes elastic again, others use defaults.
    pub fn clear_width(&mut self, col: SortColumn) {
        self.width_of.remove(&col);
    }
}

/// Usable header width range for drag-resize.
pub const MIN_COL_W: f32 = 40.0;
pub const MAX_COL_W: f32 = 600.0;

pub fn clamp_col_width(w: f32) -> f32 {
    if w.is_finite() {
        w.clamp(MIN_COL_W, MAX_COL_W)
    } else {
        MIN_COL_W
    }
}
#[cfg(windows)]
fn is_hidden(_name: &str, md: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    md.file_attributes() & 0x2 != 0 // FILE_ATTRIBUTE_HIDDEN
}

#[cfg(not(windows))]
fn is_hidden(name: &str, _md: &std::fs::Metadata) -> bool {
    name.starts_with('.')
}

/// Lists a directory. Entries whose metadata can't be read are skipped.
pub fn list_dir(path: &Path, show_hidden: bool) -> io::Result<Vec<Entry>> {
    let mut out = Vec::new();
    for de in std::fs::read_dir(path)? {
        let Ok(de) = de else { continue };
        let Ok(md) = de.metadata() else { continue };
        let name = de.file_name().to_string_lossy().into_owned();
        let hidden = is_hidden(&name, &md);
        if hidden && !show_hidden {
            continue;
        }
        let is_dir = md.is_dir();
        out.push(Entry {
            path: de.path(),
            size: if is_dir { 0 } else { md.len() },
            modified: md.modified().ok(),
            is_dir,
            hidden,
            name,
        });
    }
    Ok(out)
}

/// ".txt" for files, "" for dirs/dotfiles/no-extension; used by the Extension column.
pub fn extension_of(name: &str, is_dir: bool) -> String {
    if is_dir {
        return String::new();
    }
    match Path::new(name).extension() {
        Some(e) => format!(".{}", e.to_string_lossy().to_lowercase()),
        None => String::new(),
    }
}

/// Preview kinds by extension (lowercase, with dot).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewKind {
    Image,
    Text,
    Other,
}

pub fn preview_kind(name: &str) -> PreviewKind {
    let e = Path::new(name)
        .extension()
        .map(|x| x.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    match e.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp" | "ico" | "tif" | "tiff" | "avif" => {
            PreviewKind::Image
        }
        "txt" | "md" | "log" | "rs" | "toml" | "json" | "xml" | "html" | "htm" | "css" | "js"
        | "ts" | "py" | "c" | "cpp" | "h" | "csv" | "ini" | "yaml" | "yml" => PreviewKind::Text,
        _ => PreviewKind::Other,
    }
}

/// First `max` bytes of a text file as lossy UTF-8; caller checks size first.
pub fn read_text_preview(path: &Path, max: usize) -> std::io::Result<String> {
    use std::io::Read;
    let mut f = std::fs::File::open(path)?;
    let mut buf = vec![0u8; max];
    let n = f.read(&mut buf)?;
    buf.truncate(n);
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

pub fn display_name(name: &str, is_dir: bool, show_ext: bool) -> String {
    if show_ext || is_dir {
        return name.to_string();
    }
    let p = Path::new(name);
    match (p.file_stem(), p.extension()) {
        (Some(stem), Some(_)) if !name.starts_with('.') || name[1..].contains('.') => {
            stem.to_string_lossy().into_owned()
        }
        _ => name.to_string(),
    }
}

/// --- Display bidi (egui lays out LTR only; Persian/Arabic needs visual order) ---
///
/// `visual_order` converts logical-order text to the visual order an LTR renderer
/// must paint: RTL runs reversed, Arabic letters shaped (presentation forms),
/// paragraph direction = first strong char. LTR-only text passes through unchanged.
/// ponytail: simplified bidi (no UAX#9 embedding levels, no NSM reordering beyond
/// keeping marks with their base, no bracket mirroring); handles paths/names:
/// Latin/ASCII, Arabic-script (AL/R), digits, spaces, path separators. Extend
/// `char_class` only if mixed-script filenames break.
pub fn visual_order(s: &str) -> String {
    if !s.chars().any(is_rtl) {
        return s.to_string();
    }
    // Tokens: (text, is_rtl_run). Neutrals attached to the preceding strong run
    // (leading neutrals form their own token, resolved by paragraph direction).
    #[derive(Clone)]
    enum Tok {
        Ltr(String),
        Rtl(String),
        Neu(String),
    }
    let mut toks: Vec<Tok> = Vec::new();
    for ch in s.chars() {
        let kind = char_class(ch);
        let last_rtl = matches!(toks.last(), Some(Tok::Rtl(_)));
        match kind {
            Cls::Ltr => match toks.last_mut() {
                Some(Tok::Ltr(v)) if !last_rtl => v.push(ch),
                _ => toks.push(Tok::Ltr(ch.to_string())),
            },
            Cls::Rtl => match toks.last_mut() {
                Some(Tok::Rtl(v)) => v.push(ch),
                _ => toks.push(Tok::Rtl(ch.to_string())),
            },
            Cls::Neu => match toks.last_mut() {
                Some(Tok::Ltr(v)) => v.push(ch),
                Some(Tok::Rtl(v)) => v.push(ch),
                Some(Tok::Neu(v)) => v.push(ch),
                None => toks.push(Tok::Neu(ch.to_string())),
            },
        }
    }
    // Paragraph direction: first strong token wins (leading neutrals take it).
    let para_rtl = matches!(
        toks.iter().find(|k| !matches!(k, Tok::Neu(_))),
        Some(Tok::Rtl(_))
    );
    let mut out = String::new();
    if para_rtl {
        for k in toks.iter().rev() {
            match k {
                Tok::Rtl(v) => out.push_str(&shape_rtl(v)),
                Tok::Ltr(v) => out.push_str(v),
                Tok::Neu(v) => out.push_str(v),
            }
        }
    } else {
        for k in &toks {
            match k {
                Tok::Rtl(v) => out.push_str(&shape_rtl(v)),
                Tok::Ltr(v) | Tok::Neu(v) => out.push_str(v),
            }
        }
    }
    out
}

/// Visual-order a path: each `\\`-separated component rendered on its own,
/// components kept in logical (left-to-right) sequence. `C:\\Users\\علی` displays
/// as `C:\\Users\\` + shaped-visual علی. Pure-LTR paths pass through (drive colon,
/// dots in extensions stay logical — the common case).
pub fn display_path(p: &std::path::Path) -> String {
    let s = p.display().to_string();
    if !s.chars().any(is_rtl) {
        return s;
    }
    s.split('\\')
        .map(visual_order)
        .collect::<Vec<_>>()
        .join("\\")
}

#[derive(Clone, Copy, PartialEq)]
enum Cls {
    Ltr,
    Rtl,
    Neu,
}

fn is_rtl(ch: char) -> bool {
    let c = ch as u32;
    (0x0590..=0x08FF).contains(&c)
        || (0xFB1D..=0xFDFD).contains(&c)
        || (0xFE70..=0xFEFC).contains(&c)
        || (0x0600..=0x06FF).contains(&c)
}

fn char_class(ch: char) -> Cls {
    let c = ch as u32;
    if (0x0600..=0x06FF).contains(&c)
        || (0x0590..=0x05FF).contains(&c)
        || (0xFB50..=0xFDFD).contains(&c)
        || (0xFE70..=0xFEFC).contains(&c)
    {
        // Arabic-Indic digits (U+0660..0669, U+06F0..06F9) render LTR within RTL text.
        if (0x0660..=0x0669).contains(&c) || (0x06F0..=0x06F9).contains(&c) {
            Cls::Ltr
        } else {
            Cls::Rtl
        }
    } else if ch.is_alphanumeric() || c < 0x80 {
        Cls::Ltr
    } else {
        Cls::Neu
    }
}

// Arabic shaping: (isolated, final, initial, medial) presentation forms.
// Right-joining only: (isolated, final). Non-joining: isolated only (None rest).
type Forms = (char, Option<char>, Option<char>, Option<char>);

fn arabic_forms(ch: char) -> Option<Forms> {
    let f = |i: u32, fin: u32, ini: u32, med: u32| {
        // Right-joining letters pass ini=med=0: no initial/medial form exists.
        let opt = |c: u32| if c == 0 { None } else { char::from_u32(c) };
        Some((
            char::from_u32(i)?,
            Some(char::from_u32(fin)?),
            opt(ini),
            opt(med),
        ))
    };
    let r = |i: u32, fin: u32| Some((char::from_u32(i)?, Some(char::from_u32(fin)?), None, None));
    let n = |i: u32| Some((char::from_u32(i)?, None, None, None));
    match ch {
        '\u{0621}' => n(0xFE80),
        '\u{0622}' => f(0xFE81, 0xFE82, 0x0000, 0x0000),
        '\u{0623}' => f(0xFE83, 0xFE84, 0x0000, 0x0000),
        '\u{0624}' => f(0xFE85, 0xFE86, 0x0000, 0x0000),
        '\u{0625}' => f(0xFE87, 0xFE88, 0x0000, 0x0000),
        '\u{0627}' => f(0xFE8D, 0xFE8E, 0x0000, 0x0000),
        '\u{0628}' => f(0xFE8F, 0xFE90, 0xFE91, 0xFE92),
        '\u{0629}' => f(0xFE93, 0xFE94, 0x0000, 0x0000),
        '\u{062A}' => f(0xFE95, 0xFE96, 0xFE97, 0xFE98),
        '\u{062B}' => f(0xFE99, 0xFE9A, 0xFE9B, 0xFE9C),
        '\u{062C}' => f(0xFE9D, 0xFE9E, 0xFE9F, 0xFEA0),
        '\u{062D}' => f(0xFEA1, 0xFEA2, 0xFEA3, 0xFEA4),
        '\u{062E}' => f(0xFEA5, 0xFEA6, 0xFEA7, 0xFEA8),
        '\u{062F}' => r(0xFEA9, 0xFEAA),
        '\u{0630}' => r(0xFEAB, 0xFEAC),
        '\u{0631}' => r(0xFEAD, 0xFEAE),
        '\u{0632}' => r(0xFEAF, 0xFEB0),
        '\u{0633}' => f(0xFEB1, 0xFEB2, 0xFEB3, 0xFEB4),
        '\u{0634}' => f(0xFEB5, 0xFEB6, 0xFEB7, 0xFEB8),
        '\u{0635}' => f(0xFEB9, 0xFEBA, 0xFEBB, 0xFEBC),
        '\u{0636}' => f(0xFEBD, 0xFEBE, 0xFEBF, 0xFEC0),
        '\u{0637}' => f(0xFEC1, 0xFEC2, 0xFEC3, 0xFEC4),
        '\u{0638}' => f(0xFEC5, 0xFEC6, 0xFEC7, 0xFEC8),
        '\u{0639}' => f(0xFEC9, 0xFECA, 0xFECB, 0xFECC),
        '\u{063A}' => f(0xFECD, 0xFECE, 0xFECF, 0xFED0),
        '\u{0641}' => f(0xFED1, 0xFED2, 0xFED3, 0xFED4),
        '\u{0642}' => f(0xFED5, 0xFED6, 0xFED7, 0xFED8),
        '\u{0643}' => f(0xFED9, 0xFEDA, 0xFEDB, 0xFEDC),
        '\u{0644}' => f(0xFEDD, 0xFEDE, 0xFEDF, 0xFEE0),
        '\u{0645}' => f(0xFEE1, 0xFEE2, 0xFEE3, 0xFEE4),
        '\u{0646}' => f(0xFEE5, 0xFEE6, 0xFEE7, 0xFEE8),
        '\u{0647}' => f(0xFEE9, 0xFEEA, 0xFEEB, 0xFEEC),
        '\u{0648}' => r(0xFEED, 0xFEEE),
        '\u{0649}' => f(0xFEEF, 0xFEF0, 0x0000, 0x0000),
        '\u{064A}' => f(0xFEF1, 0xFEF2, 0xFEF3, 0xFEF4),
        '\u{067E}' => f(0xFB56, 0xFB57, 0xFB58, 0xFB59),
        '\u{0686}' => f(0xFB7A, 0xFB7B, 0xFB7C, 0xFB7D),
        '\u{0698}' => r(0xFB8A, 0xFB8B),
        '\u{06AF}' => f(0xFB92, 0xFB93, 0xFB94, 0xFB95),
        '\u{06CC}' => f(0xFBFC, 0xFBFD, 0xFBFE, 0xFBFF),
        '\u{06C1}' => f(0xFBAA, 0xFBAAB, 0xFBAC, 0x0000),
        '\u{06BE}' => f(0xFB80, 0xFB81, 0xFB82, 0xFB83),
        '\u{06C0}' => r(0xFB84, 0xFB85),
        '\u{06D2}' => r(0xFBAC, 0xFBAD),
        '\u{06C2}' => r(0xFB4D, 0xFB4E),
        '\u{06CB}' => f(0xFB7E, 0xFB7F, 0xFB80, 0xFB81),
        _ => None,
    }
}

fn joins_to_next(ch: char) -> bool {
    arabic_forms(ch).is_some_and(|(_, fin, ini, _)| fin.is_some() && ini.is_some())
}
fn joins_from_prev(ch: char) -> bool {
    arabic_forms(ch).is_some_and(|(_, fin, _, _)| fin.is_some())
}

fn shape_rtl(run: &str) -> String {
    let chars: Vec<char> = run.chars().collect();
    let mut shaped: Vec<char> = Vec::with_capacity(chars.len());
    for (i, &ch) in chars.iter().enumerate() {
        let Some((iso, fin, ini, med)) = arabic_forms(ch) else {
            shaped.push(ch);
            continue;
        };
        let prev_joins = i > 0 && joins_to_next(chars[i - 1]);
        let next_joins = i + 1 < chars.len()
            && arabic_forms(chars[i + 1]).is_some_and(|(_, f2, _, _)| f2.is_some())
            && joins_from_prev(ch);
        let pick = if prev_joins && next_joins {
            med.unwrap_or(iso)
        } else if prev_joins {
            fin.unwrap_or(iso)
        } else if next_joins {
            ini.unwrap_or(iso)
        } else {
            iso
        };
        shaped.push(pick);
    }
    shaped.reverse();
    shaped.into_iter().collect()
}
fn name_cmp(a: &Entry, b: &Entry) -> Ordering {
    natural::natural_cmp(&a.name, &b.name)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupBy {
    None,
    Name,
    Type,
    Modified,
    Size,
}

impl GroupBy {
    pub const ALL: [Self; 5] = [
        Self::None,
        Self::Name,
        Self::Type,
        Self::Modified,
        Self::Size,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::Name => "Name",
            Self::Type => "Type",
            Self::Modified => "Date modified",
            Self::Size => "Size",
        }
    }
    pub fn key(self, e: &Entry) -> String {
        if e.is_dir {
            return "Folders".into();
        }
        match self {
            Self::None => String::new(),
            Self::Name => e.name.chars().next().map_or_else(
                || "#".into(),
                |c| {
                    if c.is_alphabetic() {
                        c.to_uppercase().collect()
                    } else {
                        "#".into()
                    }
                },
            ),
            Self::Type => e.type_name(),
            Self::Modified => e.modified.map_or_else(
                || "Unknown date".into(),
                |t| format_time(t, 0, Calendar::Gregorian)[..7].to_string(),
            ),
            Self::Size => match e.size {
                0..=1023 => "< 1 KB",
                1024..=1_048_575 => "1 KB – 1 MB",
                1_048_576..=1_073_741_823 => "1 MB – 1 GB",
                _ => "≥ 1 GB",
            }
            .into(),
        }
    }
}

/// Group order first, requested sort inside each group; folders remain first.
pub fn sort_grouped(entries: &mut Vec<Entry>, by: GroupBy, column: SortColumn, ascending: bool) {
    sort_entries(entries, column, ascending);
    if by == GroupBy::None {
        return;
    }
    let mut keyed: Vec<_> = entries.drain(..).map(|e| (by.key(&e), e)).collect();
    keyed.sort_by(|(a, ea), (b, eb)| {
        eb.is_dir.cmp(&ea.is_dir).then_with(|| {
            let ord = if by == GroupBy::Size {
                let rank = |e: &Entry| match e.size {
                    0..=1023 => 0,
                    1024..=1_048_575 => 1,
                    1_048_576..=1_073_741_823 => 2,
                    _ => 3,
                };
                rank(ea).cmp(&rank(eb))
            } else {
                natural::natural_cmp(a, b)
            };
            if ascending {
                ord
            } else {
                ord.reverse()
            }
        })
    });
    entries.extend(keyed.into_iter().map(|(_, e)| e));
}

/// Group headers occupy virtual rows, retaining entry indices for selection.
pub fn grouped_rows(entries: &[Entry], by: GroupBy) -> Vec<(Option<usize>, String)> {
    let mut rows = Vec::with_capacity(entries.len());
    let mut last = String::new();
    for (i, entry) in entries.iter().enumerate() {
        let key = by.key(entry);
        if by != GroupBy::None && (i == 0 || last != key) {
            rows.push((None, key.clone()));
        }
        last = key;
        rows.push((Some(i), String::new()));
    }
    rows
}

/// Select next matching name, wrapping after cursor; case-insensitive Unicode.
pub fn find_prefix(entries: &[Entry], query: &str, cursor: Option<usize>) -> Option<usize> {
    if query.is_empty() || entries.is_empty() {
        return None;
    }
    let needle = query.to_lowercase();
    let start = cursor.map_or(0, |i| (i + 1) % entries.len());
    (0..entries.len())
        .map(|n| (start + n) % entries.len())
        .find(|&i| entries[i].name.to_lowercase().starts_with(&needle))
}

/// Folders always first; `ascending` applies within each group. Ties break by name.
pub fn sort_entries(entries: &mut [Entry], column: SortColumn, ascending: bool) {
    entries.sort_by(|a, b| {
        b.is_dir.cmp(&a.is_dir).then_with(|| {
            let ord = match column {
                SortColumn::Name => name_cmp(a, b),
                SortColumn::Modified => a.modified.cmp(&b.modified).then_with(|| name_cmp(a, b)),
                SortColumn::Type => a
                    .type_name()
                    .to_lowercase()
                    .cmp(&b.type_name().to_lowercase())
                    .then_with(|| name_cmp(a, b)),
                SortColumn::Extension => extension_of(&a.name, a.is_dir)
                    .cmp(&extension_of(&b.name, b.is_dir))
                    .then_with(|| name_cmp(a, b)),
                SortColumn::Size => a.size.cmp(&b.size).then_with(|| name_cmp(a, b)),
            };
            if ascending {
                ord
            } else {
                ord.reverse()
            }
        })
    });
}

/// Explorer-like name order (StrCmpLogicalW semantics), pure Rust.
pub mod natural {
    use std::cmp::Ordering;
    use std::iter::Peekable;
    use std::str::Chars;

    /// Case-insensitive; ASCII digit runs compare by numeric value (any length).
    /// Names equal by value ("a01" vs "a1") fall back to plain text order, so the order is total.
    pub fn natural_cmp(a: &str, b: &str) -> Ordering {
        let (la, lb) = (a.to_lowercase(), b.to_lowercase());
        let (mut x, mut y) = (la.chars().peekable(), lb.chars().peekable());
        loop {
            let ord = match (x.peek().copied(), y.peek().copied()) {
                (None, None) => break,
                (None, Some(_)) => Ordering::Less,
                (Some(_), None) => Ordering::Greater,
                (Some(c), Some(d)) => match (c.is_ascii_digit(), d.is_ascii_digit()) {
                    (true, true) => cmp_num(&digits(&mut x), &digits(&mut y)),
                    // A number sorts where its digits would; never Equal against a non-digit.
                    (true, false) => '0'.cmp(&d),
                    (false, true) => c.cmp(&'0'),
                    (false, false) => {
                        x.next();
                        y.next();
                        c.cmp(&d)
                    }
                },
            };
            if ord != Ordering::Equal {
                return ord;
            }
        }
        la.cmp(&lb).then_with(|| a.cmp(b))
    }

    fn digits(it: &mut Peekable<Chars>) -> String {
        let mut s = String::new();
        while let Some(c) = it.next_if(char::is_ascii_digit) {
            s.push(c);
        }
        s
    }

    fn cmp_num(a: &str, b: &str) -> Ordering {
        let (a, b) = (a.trim_start_matches('0'), b.trim_start_matches('0'));
        a.len().cmp(&b.len()).then_with(|| a.cmp(b))
    }

    #[cfg(test)]
    mod tests {
        use super::natural_cmp;
        use std::cmp::Ordering::*;

        #[test]
        fn numbers_by_value() {
            assert_eq!(natural_cmp("file2", "file10"), Less);
            assert_eq!(natural_cmp("file10", "file2"), Greater);
            assert_eq!(natural_cmp("9", "10"), Less);
        }

        #[test]
        fn leading_zeros_stable_and_total() {
            assert_eq!(natural_cmp("a01", "a1"), Less);
            assert_eq!(natural_cmp("a1", "a01"), Greater);
            assert_eq!(natural_cmp("a01", "a01"), Equal);
            assert_eq!(natural_cmp("a01", "a2"), Less);
            assert_eq!(natural_cmp("a001", "a01"), Less);
        }

        #[test]
        fn case_insensitive() {
            assert_eq!(natural_cmp("Banana", "apple"), Greater);
            assert_eq!(natural_cmp("FILE2", "file10"), Less);
            // Only case differs: still total, never Equal.
            assert_ne!(natural_cmp("Readme", "readme"), Equal);
            assert_eq!(
                natural_cmp("Readme", "readme"),
                natural_cmp("readme", "Readme").reverse()
            );
        }

        #[test]
        fn mixed_text_and_digits() {
            assert_eq!(natural_cmp("a1b2", "a1b10"), Less);
            assert_eq!(natural_cmp("x2y", "x10a"), Less);
            assert_eq!(natural_cmp("1abc", "abc"), Less);
            assert_eq!(natural_cmp("a1", "a"), Greater);
            assert_eq!(natural_cmp("a_1", "a1"), Greater);
            let mut v = vec!["img12.png", "img2.png", "IMG1.png", "img10.png", "a", "img"];
            v.sort_by(|a, b| natural_cmp(a, b));
            assert_eq!(
                v,
                ["a", "img", "IMG1.png", "img2.png", "img10.png", "img12.png"]
            );
        }

        #[test]
        fn empty_strings() {
            assert_eq!(natural_cmp("", ""), Equal);
            assert_eq!(natural_cmp("", "a"), Less);
            assert_eq!(natural_cmp("0", ""), Greater);
        }

        #[test]
        fn digit_runs_longer_than_u64() {
            let big = "99999999999999999999999999"; // > u64::MAX
            let bigger = "100000000000000000000000000";
            assert_eq!(natural_cmp(&format!("f{big}"), &format!("f{bigger}")), Less);
            assert_eq!(
                natural_cmp(&format!("f{bigger}x"), &format!("f{big}y")),
                Greater
            );
            assert_eq!(natural_cmp(&format!("f000{big}"), &format!("f{big}")), Less);
        }
    }
}

/// Quick access folders under %USERPROFILE% that exist.
/// ponytail: ignores OneDrive/registry redirection; use SHGetKnownFolderPath if needed.
pub fn known_folders() -> Vec<(&'static str, PathBuf)> {
    let Some(home) = std::env::var_os("USERPROFILE") else {
        return Vec::new();
    };
    let home = PathBuf::from(home);
    [
        "Desktop",
        "Documents",
        "Downloads",
        "Pictures",
        "Music",
        "Videos",
    ]
    .into_iter()
    .map(|n| (n, home.join(n)))
    .filter(|(_, p)| p.is_dir())
    .collect()
}

/// Explorer-style "Type" column text: "TXT File", "File folder", or "File".
pub fn type_label(name: &str, is_dir: bool) -> String {
    if is_dir {
        return "File folder".into();
    }
    match Path::new(name).extension() {
        Some(ext) => format!("{} File", ext.to_string_lossy().to_uppercase()),
        None => "File".into(),
    }
}

/// Human-readable size: "512 bytes", "1.5 KB", "12 MB" (1024-based, like Explorer).
pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["KB", "MB", "GB", "TB", "PB", "EB"];
    if bytes < 1024 {
        return format!("{bytes} bytes");
    }
    let mut v = bytes as f64 / 1024.0;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if v < 10.0 {
        format!("{v:.1} {}", UNITS[u])
    } else {
        format!("{v:.0} {}", UNITS[u])
    }
}

/// Indices selected by Shift+click from `anchor` to `target`, in either direction.
pub fn range_select(anchor: usize, target: usize) -> std::ops::RangeInclusive<usize> {
    anchor.min(target)..=anchor.max(target)
}

/// Selection after a right-click on item `hit` (`None`: empty space), like Explorer: a
/// selected item keeps the whole selection, any other item becomes the only one, empty space
/// clears it.
pub fn selection_on_right_click(selected: &BTreeSet<usize>, hit: Option<usize>) -> BTreeSet<usize> {
    match hit {
        Some(i) if selected.contains(&i) => selected.clone(),
        Some(i) => BTreeSet::from([i]),
        None => BTreeSet::new(),
    }
}

/// Rows (pitch `row_h`) of a `len`-row list that intersect a viewport scrolled to `offset`.
pub fn visible_range(
    offset: f32,
    viewport_height: f32,
    row_h: f32,
    len: usize,
) -> std::ops::Range<usize> {
    if row_h <= 0.0 {
        return 0..len;
    }
    let top = offset.max(0.0);
    let first = ((top / row_h) as usize).min(len);
    let end = (((top + viewport_height.max(0.0)) / row_h).ceil() as usize).clamp(first, len);
    first..end
}

/// Scroll offset that brings `row` fully into view, moving as little as possible.
pub fn scroll_into_view(offset: f32, viewport_height: f32, row_h: f32, row: usize) -> f32 {
    let top = row as f32 * row_h;
    if top < offset {
        top
    } else {
        offset.max(top + row_h - viewport_height)
    }
}

/// Display calendar for dates. Hijri uses the tabular (arithmetical) Islamic
/// calendar: month lengths alternate 30/29, 11 leap days per 30-year cycle.
/// ponytail: tabular only, no Umm al-Qura observational table;
/// add an official table only if exact religious dates are required.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Calendar {
    #[default]
    Gregorian,
    Hijri,
}

impl Calendar {
    pub fn label(self) -> &'static str {
        match self {
            Calendar::Gregorian => "Gregorian",
            Calendar::Hijri => "Hijri",
        }
    }
}

/// Gregorian (proleptic, Hinnant civil_from_days) date for a Unix day number.
fn gregorian_ymd(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// Tabular Hijri (y, m, d) for a Unix day number. JD = unix_day + 2_440_588;
/// 1 Muharram 1 AH is JD 1_948_440 (Thursday epoch).
fn hijri_ymd(days: i64) -> (i64, i64, i64) {
    let jd = days + 2_440_588;
    let l = jd - 1_948_439 + 10_631;
    let n = (l - 1) / 10_631;
    let l = l - 10631 * n + 354;
    let j = ((10985 - l) / 5316) * ((50 * l) / 17719) + (l / 5670) * ((43 * l) / 15238);
    let l = l - ((30 - j) / 15) * ((17719 * j) / 50) - (j / 16) * ((15238 * j) / 43) + 29;
    let m = (24 * l) / 709;
    let d = l - (709 * m) / 24;
    let y = 30 * n + j - 30;
    (y, m, d)
}

/// "YYYY-MM-DD HH:MM" for `t` shifted by `offset` seconds (local offset from UTC).
/// Hijri appends " AH" (year may be <= 0 for pre-Hijra dates).
pub fn format_time(t: SystemTime, offset: i64, cal: Calendar) -> String {
    let secs = offset
        + match t.duration_since(SystemTime::UNIX_EPOCH) {
            Ok(d) => d.as_secs() as i64,
            Err(e) => -(e.duration().as_secs() as i64),
        };
    let (days, rem) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    let (y, m, d) = match cal {
        Calendar::Gregorian => gregorian_ymd(days),
        Calendar::Hijri => hijri_ymd(days),
    };
    let suffix = match cal {
        Calendar::Gregorian => "",
        Calendar::Hijri => " AH",
    };
    format!(
        "{y:04}-{m:02}-{d:02}{suffix} {:02}:{:02}",
        rem / 3600,
        rem % 3600 / 60
    )
}

/// A place a tab can show: the virtual This PC page or a real folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Location {
    ThisPc,
    Dir(PathBuf),
}

impl Location {
    pub fn dir(&self) -> Option<&Path> {
        match self {
            Location::ThisPc => None,
            Location::Dir(p) => Some(p),
        }
    }

    /// Up: a folder's parent; a drive root (no parent) goes to This PC; This PC has none.
    pub fn parent(&self) -> Option<Location> {
        let p = self.dir()?;
        Some(match p.parent().filter(|q| !q.as_os_str().is_empty()) {
            Some(q) => Location::Dir(q.to_path_buf()),
            None => Location::ThisPc,
        })
    }
}

impl std::fmt::Display for Location {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Location::ThisPc => f.write_str("This PC"),
            Location::Dir(p) => p.display().fmt(f),
        }
    }
}

/// Back/forward navigation history. Pure: never touches the filesystem.
#[derive(Debug, Clone)]
pub struct History {
    back: Vec<Location>,
    current: Location,
    forward: Vec<Location>,
}

impl History {
    pub fn new(start: Location) -> Self {
        Self {
            back: Vec::new(),
            current: start,
            forward: Vec::new(),
        }
    }

    pub fn current(&self) -> &Location {
        &self.current
    }

    /// Navigates to `p`; clears the forward stack. Pushing the current location is a no-op.
    pub fn push(&mut self, p: Location) {
        if p == self.current {
            return;
        }
        self.back.push(std::mem::replace(&mut self.current, p));
        self.forward.clear();
    }

    pub fn can_back(&self) -> bool {
        !self.back.is_empty()
    }

    pub fn can_forward(&self) -> bool {
        !self.forward.is_empty()
    }

    pub fn back(&mut self) -> Option<&Location> {
        let p = self.back.pop()?;
        self.forward.push(std::mem::replace(&mut self.current, p));
        Some(&self.current)
    }

    pub fn forward(&mut self) -> Option<&Location> {
        let p = self.forward.pop()?;
        self.back.push(std::mem::replace(&mut self.current, p));
        Some(&self.current)
    }
}

/// Recursive name search. Runs on a worker thread; results stream over a channel.
pub mod search {
    use super::{list_dir, Entry};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{self, Receiver};
    use std::sync::Arc;

    /// Walks `root` depth-first, calling `emit` for each entry whose name contains `query`
    /// (case-insensitive). Stops when `cancel` is set or `emit` returns false. Unreadable dirs are
    /// skipped; links/junctions are reported but not descended into. Returns the number of dirs read.
    pub fn walk(
        root: &Path,
        query: &str,
        show_hidden: bool,
        cancel: &AtomicBool,
        mut emit: impl FnMut(Entry) -> bool,
    ) -> usize {
        let q = query.to_lowercase();
        let mut stack = vec![root.to_path_buf()];
        let mut read = 0;
        while let Some(dir) = stack.pop() {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let Ok(entries) = list_dir(&dir, show_hidden) else {
                continue;
            };
            read += 1;
            for e in entries {
                if cancel.load(Ordering::Relaxed) {
                    return read;
                }
                if e.is_dir && e.path.symlink_metadata().is_ok_and(|m| !m.is_symlink()) {
                    stack.push(e.path.clone());
                }
                if e.name.to_lowercase().contains(&q) && !emit(e) {
                    return read;
                }
            }
        }
        read
    }

    /// Starts `walk` on a background thread. Set the flag to cancel; the channel closes when done.
    pub fn spawn(
        root: PathBuf,
        query: String,
        show_hidden: bool,
    ) -> (Receiver<Entry>, Arc<AtomicBool>) {
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let c = Arc::clone(&cancel);
        std::thread::spawn(move || walk(&root, &query, show_hidden, &c, |e| tx.send(e).is_ok()));
        (rx, cancel)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::fs;

        fn temp(tag: &str) -> PathBuf {
            let d = std::env::temp_dir().join(format!("rwm_search_{}_{}", tag, std::process::id()));
            let _ = fs::remove_dir_all(&d);
            fs::create_dir_all(&d).unwrap();
            d
        }

        fn sorted(v: impl IntoIterator<Item = Entry>) -> Vec<String> {
            let mut n: Vec<_> = v.into_iter().map(|e| e.name).collect();
            n.sort();
            n
        }

        #[test]
        fn finds_matches_case_insensitively() {
            let d = temp("find");
            fs::create_dir_all(d.join("docs").join("deep").join("ALPHA")).unwrap();
            fs::write(d.join("Alpha.TXT"), b"").unwrap();
            fs::write(d.join("beta.txt"), b"").unwrap();
            fs::write(d.join("docs").join("alphabet.md"), b"").unwrap();
            fs::write(d.join("docs").join("other.rs"), b"").unwrap();
            fs::write(d.join("docs").join("deep").join("ALPHA").join("x.txt"), b"").unwrap();
            let want = ["ALPHA", "Alpha.TXT", "alphabet.md"];
            for q in ["alpha", "ALPHA", "aLpHa"] {
                let (rx, _) = spawn(d.clone(), q.into(), true);
                assert_eq!(sorted(rx), want, "{q}"); // iterating ends when the worker finishes
            }
            let mut hits = Vec::new();
            let read = walk(&d, "X.TXT", true, &AtomicBool::new(false), |e| {
                hits.push(e);
                true
            });
            assert_eq!(read, 4, "root, docs, deep, ALPHA");
            assert_eq!(hits.len(), 1);
            assert_eq!(
                hits[0].path,
                d.join("docs").join("deep").join("ALPHA").join("x.txt")
            );
            fs::remove_dir_all(&d).unwrap();
        }

        #[test]
        fn cancellation_stops_early() {
            let d = temp("cancel");
            fs::write(d.join("hit_root.txt"), b"").unwrap();
            for i in 0..20 {
                let sub = d.join(format!("d{i:02}"));
                fs::create_dir(&sub).unwrap();
                fs::write(sub.join("hit.txt"), b"").unwrap();
            }
            let cancel = AtomicBool::new(false);
            assert_eq!(walk(&d, "hit", true, &cancel, |_| true), 21);
            let mut n = 0;
            let read = walk(&d, "hit", true, &cancel, |_| {
                n += 1;
                cancel.store(true, Ordering::Relaxed);
                true
            });
            assert_eq!((n, read), (1, 1), "must stop right after cancel");
            assert_eq!(
                walk(&d, "hit", true, &cancel, |_| panic!("already cancelled")),
                0
            );
            // Background worker: setting the flag ends it (the channel closes, so this terminates).
            let (rx, c) = spawn(d.clone(), "hit".into(), true);
            c.store(true, Ordering::Relaxed);
            assert!(rx.iter().count() <= 21);
            fs::remove_dir_all(&d).unwrap();
        }

        #[test]
        fn unreadable_root_is_skipped() {
            let missing = std::env::temp_dir().join("rwm_search_missing_dir_xyz");
            assert_eq!(
                walk(&missing, "a", true, &AtomicBool::new(false), |_| true),
                0
            );
        }
    }
}

/// File operations. Every fn reports its own error and never deletes a source unless its copy completed.
pub mod ops {
    use std::ffi::{OsStr, OsString};
    use std::fs;
    use std::io;
    use std::path::{Path, PathBuf};

    const RESERVED: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];

    /// Rejects names Windows can't create: empty, too long, `<>:"/\|?*` or control chars,
    /// trailing dot/space, reserved device names (also with an extension, e.g. `nul.txt`).
    pub fn validate_name(name: &str) -> Result<(), String> {
        if name.trim().is_empty() {
            return Err("Name cannot be empty".into());
        }
        if name.chars().count() > 255 {
            return Err("Name is too long".into());
        }
        if name
            .chars()
            .any(|c| r#"<>:"/\|?*"#.contains(c) || c.is_control())
        {
            return Err(
                r#"A name can't contain any of these characters: \ / : * ? " < > |"#.into(),
            );
        }
        if name.ends_with(['.', ' ']) {
            return Err("Name cannot end with a dot or a space".into());
        }
        let base = name.split('.').next().unwrap_or_default().trim_end();
        if RESERVED.iter().any(|r| r.eq_ignore_ascii_case(base)) {
            return Err(format!("{base} is a reserved name"));
        }
        Ok(())
    }

    fn canon(p: &Path) -> PathBuf {
        fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
    }

    fn exists(p: &Path) -> bool {
        p.symlink_metadata().is_ok()
    }

    pub(super) fn label(p: &Path) -> String {
        p.file_name().map_or_else(
            || p.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        )
    }

    /// True if `dest` is `src` or inside it.
    pub fn is_within(dest: &Path, src: &Path) -> bool {
        canon(dest).starts_with(canon(src))
    }

    /// First `dir/name(n)` for n = 0, 1, 2... that doesn't exist.
    fn first_free(dir: &Path, name: impl Fn(u32) -> OsString) -> PathBuf {
        (0..)
            .map(|n| dir.join(name(n)))
            .find(|p| !exists(p))
            .expect("free name")
    }

    /// `name` if free in `dir`, else Explorer-style "stem - Copy.ext", "stem - Copy (2).ext", ...
    pub fn unique_copy_path(dir: &Path, name: &OsStr, is_dir: bool) -> PathBuf {
        let p = Path::new(name);
        let (stem, ext) = match (p.file_stem(), p.extension()) {
            (Some(s), Some(e)) if !is_dir => (s, Some(e)),
            _ => (name, None),
        };
        first_free(dir, |n| {
            if n == 0 {
                return name.to_os_string();
            }
            let mut s = stem.to_os_string();
            s.push(if n == 1 {
                " - Copy".to_string()
            } else {
                format!(" - Copy ({n})")
            });
            if let Some(e) = ext {
                s.push(".");
                s.push(e);
            }
            s
        })
    }

    /// Creates "New folder", "New folder (2)", ... in `dir`.
    pub fn new_folder(dir: &Path) -> io::Result<PathBuf> {
        let p = first_free(dir, |n| {
            if n == 0 {
                "New folder".into()
            } else {
                format!("New folder ({})", n + 1).into()
            }
        });
        fs::create_dir(&p)?;
        Ok(p)
    }

    /// Called before each file (0 bytes) and after each written chunk; returns false to cancel.
    pub type Tick<'a> = dyn FnMut(&Path, u64) -> bool + 'a;

    pub(super) const CHUNK: usize = 1 << 20;

    fn cancelled() -> io::Error {
        io::Error::new(io::ErrorKind::Interrupted, "cancelled")
    }

    fn copy_children(src: &Path, dst: &Path, tick: &mut Tick) -> io::Result<()> {
        for de in fs::read_dir(src)? {
            let de = de?;
            copy_new_with(&de.path(), &dst.join(de.file_name()), tick)?;
        }
        Ok(())
    }

    /// Copies file contents in chunks so a cancel takes effect mid-file. Keeps the modified time.
    /// ponytail: hidden/system attributes and alternate data streams aren't copied; use
    /// CopyFileExW with a progress routine once win.rs exists.
    fn copy_file(src: &Path, dst: &Path, tick: &mut Tick) -> io::Result<()> {
        use io::{Read, Write};
        if !tick(src, 0) {
            return Err(cancelled());
        }
        let mut input = fs::File::open(src)?;
        // Reserve the name first so an existing file is never overwritten (and never cleaned up).
        let mut out = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(dst)?;
        let mut copy = || -> io::Result<()> {
            let mut buf = vec![0; CHUNK];
            loop {
                let n = match input.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e),
                };
                out.write_all(&buf[..n])?;
                if !tick(src, n as u64) {
                    return Err(cancelled());
                }
            }
            if let Ok(t) = input.metadata().and_then(|m| m.modified()) {
                let _ = out.set_modified(t);
            }
            Ok(())
        };
        let r = copy();
        drop(out);
        if r.is_err() {
            let _ = fs::remove_file(dst);
        }
        r
    }

    /// Recursively copies `src` to `dst`, which must not exist. On failure removes only what it created.
    pub fn copy_new(src: &Path, dst: &Path) -> io::Result<()> {
        copy_new_with(src, dst, &mut |_, _| true)
    }

    /// `copy_new` with progress/cancel. A cancel is an `Interrupted` error and cleans up like a failure.
    /// ponytail: links aren't followed (dir links fail with an error); add reparse-point handling if needed.
    pub fn copy_new_with(src: &Path, dst: &Path, tick: &mut Tick) -> io::Result<()> {
        if fs::symlink_metadata(src)?.is_dir() {
            if !tick(src, 0) {
                return Err(cancelled());
            }
            fs::create_dir(dst)?;
            let r = copy_children(src, dst, tick);
            if r.is_err() {
                let _ = fs::remove_dir_all(dst);
            }
            r
        } else {
            copy_file(src, dst, tick)
        }
    }

    /// Cross-volume move: the source is deleted only after the copy fully succeeded.
    pub(super) fn copy_then_delete(src: &Path, dst: &Path) -> io::Result<()> {
        copy_then_delete_with(src, dst, &mut |_, _| true)
    }

    pub(super) fn copy_then_delete_with(src: &Path, dst: &Path, tick: &mut Tick) -> io::Result<()> {
        copy_new_with(src, dst, tick)?;
        delete_permanently(src)
    }

    /// Moves `src` to `dst` (must not exist): rename, falling back to copy+delete across volumes.
    pub fn move_item_with(src: &Path, dst: &Path, tick: &mut Tick) -> io::Result<()> {
        if exists(dst) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "a file or folder with that name already exists",
            ));
        }
        match fs::rename(src, dst) {
            Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {
                copy_then_delete_with(src, dst, tick)
            }
            r => r,
        }
    }

    /// Pastes one item into `dest` by copy (with "- Copy" naming) or move. Returns the new path.
    pub fn paste_item(src: &Path, dest: &Path, cut: bool) -> Result<PathBuf, String> {
        paste_item_with(src, dest, cut, &mut |_, _| true)
    }

    pub fn paste_item_with(
        src: &Path,
        dest: &Path,
        cut: bool,
        tick: &mut Tick,
    ) -> Result<PathBuf, String> {
        let name = src
            .file_name()
            .ok_or_else(|| format!("{}: cannot paste a drive", src.display()))?;
        let lbl = name.to_string_lossy();
        if is_within(dest, src) {
            return Err(format!(
                "{lbl}: the destination folder is inside the source folder"
            ));
        }
        let err = |e: io::Error| format!("{lbl}: {e}");
        if cut {
            if src.parent().is_some_and(|p| canon(p) == canon(dest)) {
                return Ok(src.to_path_buf()); // same folder: nothing to do, like Explorer
            }
            let dst = dest.join(name);
            move_item_with(src, &dst, tick).map_err(err)?;
            Ok(dst)
        } else {
            let is_dir = fs::symlink_metadata(src).map_err(err)?.is_dir();
            let dst = unique_copy_path(dest, name, is_dir);
            copy_new_with(src, &dst, tick).map_err(err)?;
            Ok(dst)
        }
    }

    /// Renames `p` within its folder. Never overwrites; case-only changes are allowed.
    pub fn rename(p: &Path, new_name: &str) -> Result<PathBuf, String> {
        validate_name(new_name)?;
        let dst = p.with_file_name(new_name);
        if dst == p {
            return Ok(dst);
        }
        if exists(&dst) && canon(&dst) != canon(p) {
            return Err(format!(
                "{new_name}: a file or folder with that name already exists"
            ));
        }
        fs::rename(p, &dst).map_err(|e| format!("{}: {e}", label(p)))?;
        Ok(dst)
    }

    /// Sends `p` to the Recycle Bin.
    pub fn recycle(p: &Path) -> Result<(), String> {
        trash::delete(p).map_err(|e| format!("{}: {e}", label(p)))
    }

    /// Permanently deletes a file or folder tree. Links are removed, not followed.
    pub fn delete_permanently(p: &Path) -> io::Result<()> {
        let md = fs::symlink_metadata(p)?;
        if md.is_dir() {
            fs::remove_dir_all(p)
        } else if md.is_symlink() {
            fs::remove_file(p).or_else(|_| fs::remove_dir(p)) // Windows dir links need remove_dir
        } else {
            fs::remove_file(p)
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn temp(tag: &str) -> PathBuf {
            let d = std::env::temp_dir().join(format!("rwm_ops_{}_{}", tag, std::process::id()));
            let _ = fs::remove_dir_all(&d);
            fs::create_dir_all(&d).unwrap();
            d
        }

        /// src/{a.txt, sub/b.txt, sub/deep/}
        fn tree(root: &Path) -> PathBuf {
            let s = root.join("src");
            fs::create_dir_all(s.join("sub").join("deep")).unwrap();
            fs::write(s.join("a.txt"), b"A").unwrap();
            fs::write(s.join("sub").join("b.txt"), b"BB").unwrap();
            s
        }

        fn assert_tree(s: &Path) {
            assert_eq!(fs::read(s.join("a.txt")).unwrap(), b"A");
            assert_eq!(fs::read(s.join("sub").join("b.txt")).unwrap(), b"BB");
            assert!(s.join("sub").join("deep").is_dir());
        }

        #[test]
        fn copy_is_recursive_and_keeps_source() {
            let d = temp("copy");
            let s = tree(&d);
            let out = d.join("out");
            fs::create_dir(&out).unwrap();
            let p = paste_item(&s, &out, false).unwrap();
            assert_eq!(p, out.join("src"));
            assert_tree(&p);
            assert_tree(&s);
            // Same folder: Explorer-style copy names.
            assert_eq!(paste_item(&s, &d, false).unwrap(), d.join("src - Copy"));
            assert_eq!(paste_item(&s, &d, false).unwrap(), d.join("src - Copy (2)"));
            assert_tree(&d.join("src - Copy (2)"));
            let f = s.join("a.txt");
            assert_eq!(paste_item(&f, &s, false).unwrap(), s.join("a - Copy.txt"));
            assert_eq!(fs::read(s.join("a - Copy.txt")).unwrap(), b"A");
            fs::remove_dir_all(&d).unwrap();
        }

        #[test]
        fn copy_never_overwrites() {
            let d = temp("noover");
            fs::write(d.join("a"), b"new").unwrap();
            fs::write(d.join("b"), b"old").unwrap();
            assert!(copy_new(&d.join("a"), &d.join("b")).is_err());
            assert_eq!(fs::read(d.join("b")).unwrap(), b"old");
            fs::remove_dir_all(&d).unwrap();
        }

        #[test]
        fn unique_names() {
            let d = temp("unique");
            assert_eq!(
                unique_copy_path(&d, OsStr::new("a.txt"), false),
                d.join("a.txt")
            );
            fs::write(d.join("a.txt"), b"").unwrap();
            assert_eq!(
                unique_copy_path(&d, OsStr::new("a.txt"), false),
                d.join("a - Copy.txt")
            );
            fs::write(d.join("a - Copy.txt"), b"").unwrap();
            assert_eq!(
                unique_copy_path(&d, OsStr::new("a.txt"), false),
                d.join("a - Copy (2).txt")
            );
            fs::write(d.join("a - Copy (2).txt"), b"").unwrap();
            assert_eq!(
                unique_copy_path(&d, OsStr::new("a.txt"), false),
                d.join("a - Copy (3).txt")
            );
            fs::create_dir(d.join("x.y")).unwrap();
            assert_eq!(
                unique_copy_path(&d, OsStr::new("x.y"), true),
                d.join("x.y - Copy")
            );
            fs::write(d.join("Makefile"), b"").unwrap();
            assert_eq!(
                unique_copy_path(&d, OsStr::new("Makefile"), false),
                d.join("Makefile - Copy")
            );
            assert_eq!(new_folder(&d).unwrap(), d.join("New folder"));
            assert_eq!(new_folder(&d).unwrap(), d.join("New folder (2)"));
            assert_eq!(new_folder(&d).unwrap(), d.join("New folder (3)"));
            assert!(d.join("New folder (3)").is_dir());
            fs::remove_dir_all(&d).unwrap();
        }

        #[test]
        fn move_file_and_folder() {
            let d = temp("move");
            let s = tree(&d);
            let out = d.join("out");
            fs::create_dir(&out).unwrap();
            let p = paste_item(&s, &out, true).unwrap();
            assert_eq!(p, out.join("src"));
            assert!(!exists(&s));
            assert_tree(&p);
            let f = p.join("a.txt");
            assert_eq!(paste_item(&f, &d, true).unwrap(), d.join("a.txt"));
            assert!(!exists(&f));
            // Same folder is a no-op.
            assert_eq!(
                paste_item(&d.join("a.txt"), &d, true).unwrap(),
                d.join("a.txt")
            );
            assert_eq!(fs::read(d.join("a.txt")).unwrap(), b"A");
            // Conflict: error, both sides untouched.
            fs::write(p.join("a.txt"), b"other").unwrap();
            assert!(paste_item(&d.join("a.txt"), &p, true).is_err());
            assert_eq!(fs::read(d.join("a.txt")).unwrap(), b"A");
            assert_eq!(fs::read(p.join("a.txt")).unwrap(), b"other");
            fs::remove_dir_all(&d).unwrap();
        }

        #[test]
        fn cross_volume_fallback_moves() {
            let d = temp("xvol");
            let s = tree(&d);
            copy_then_delete(&s, &d.join("moved")).unwrap();
            assert!(!exists(&s));
            assert_tree(&d.join("moved"));
            fs::remove_dir_all(&d).unwrap();
        }

        #[test]
        fn rejects_paste_into_self() {
            let d = temp("self");
            let s = tree(&d);
            for cut in [false, true] {
                assert!(paste_item(&s, &s, cut).is_err());
                assert!(paste_item(&s, &s.join("sub").join("deep"), cut).is_err());
            }
            assert_tree(&s);
            assert!(fs::read_dir(s.join("sub").join("deep"))
                .unwrap()
                .next()
                .is_none());
            assert_eq!(fs::read_dir(&s).unwrap().count(), 2);
            fs::remove_dir_all(&d).unwrap();
        }

        #[test]
        fn failed_copy_keeps_source() {
            let d = temp("fail");
            let s = tree(&d);
            let missing = d.join("missing");
            for cut in [false, true] {
                assert!(paste_item(&s, &missing, cut).is_err());
                assert!(paste_item(&s.join("a.txt"), &missing, cut).is_err());
            }
            assert!(copy_then_delete(&s, &missing.join("x")).is_err());
            assert_tree(&s);
            assert!(!exists(&missing));
            fs::remove_dir_all(&d).unwrap();
        }

        #[cfg(windows)]
        #[test]
        fn failure_mid_tree_cleans_up_and_keeps_source() {
            use std::os::windows::fs::OpenOptionsExt;
            let d = temp("midfail");
            let s = tree(&d);
            let locked = s.join("sub").join("locked.bin");
            fs::write(&locked, b"L").unwrap();
            let guard = fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(&locked)
                .unwrap();
            assert!(copy_new(&s, &d.join("c")).is_err());
            assert!(!exists(&d.join("c")), "partial copy must be removed");
            assert!(copy_then_delete(&s, &d.join("m")).is_err());
            assert!(!exists(&d.join("m")));
            drop(guard);
            assert_tree(&s);
            assert_eq!(fs::read(&locked).unwrap(), b"L");
            fs::remove_dir_all(&d).unwrap();
        }

        #[test]
        fn validate_name_rules() {
            for ok in [
                "a.txt",
                "New folder",
                ".gitignore",
                "CONSOLE",
                "com10",
                "a b",
                "ünï",
            ] {
                assert_eq!(validate_name(ok), Ok(()), "{ok}");
            }
            for bad in [
                "", "  ", "a<b", "a>b", "a:b", "a\"b", "a/b", "a\\b", "a|b", "a?b", "a*b", "a\tb",
                "name.", "name ", ".", "..", "CON", "nul", "Com1", "LPT9", "aux.txt", "NUL .txt",
            ] {
                assert!(validate_name(bad).is_err(), "{bad:?}");
            }
            assert!(validate_name(&"x".repeat(256)).is_err());
        }

        #[test]
        fn rename_rules() {
            let d = temp("rename");
            fs::write(d.join("a.txt"), b"A").unwrap();
            fs::write(d.join("b.txt"), b"B").unwrap();
            assert!(rename(&d.join("a.txt"), "b.txt").is_err());
            assert!(rename(&d.join("a.txt"), "bad?").is_err());
            assert_eq!(fs::read(d.join("b.txt")).unwrap(), b"B");
            assert_eq!(rename(&d.join("a.txt"), "c.txt").unwrap(), d.join("c.txt"));
            assert_eq!(fs::read(d.join("c.txt")).unwrap(), b"A");
            assert_eq!(rename(&d.join("c.txt"), "C.txt").unwrap(), d.join("C.txt"));
            let names: Vec<_> = fs::read_dir(&d)
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .collect();
            assert!(names.contains(&"C.txt".into()), "{names:?}");
            fs::remove_dir_all(&d).unwrap();
        }

        #[test]
        fn delete_permanently_removes_tree() {
            let d = temp("delete");
            let s = tree(&d);
            delete_permanently(&s).unwrap();
            assert!(!exists(&s));
            assert!(delete_permanently(&s).is_err());
            fs::remove_dir_all(&d).unwrap();
        }
    }
}

/// Paste/delete as one background job: progress over mpsc, cancel through an AtomicBool.
pub mod jobs {
    use super::ops;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{self, Receiver};
    use std::sync::Arc;

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum Kind {
        Paste { dest: PathBuf, cut: bool },
        Recycle,
        Delete,
    }

    impl Kind {
        pub fn verb(&self) -> &'static str {
            match self {
                Kind::Paste { cut: false, .. } => "Copying",
                Kind::Paste { cut: true, .. } => "Moving",
                Kind::Recycle => "Recycling",
                Kind::Delete => "Deleting",
            }
        }
    }

    /// Bytes only count for paste; deletes report items.
    #[derive(Debug, Clone, Default, PartialEq, Eq)]
    pub struct Progress {
        pub bytes_done: u64,
        pub bytes_total: u64,
        pub items_done: usize,
        pub items_total: usize,
        pub current: String,
    }

    #[derive(Debug)]
    pub enum Msg {
        Progress(Progress),
        /// One result per item started; items after a cancel are skipped.
        Done(Results),
    }

    pub type Results = Vec<Result<PathBuf, String>>;

    /// Size of all files under `p`. Links aren't followed; unreadable parts count as 0.
    fn tree_size(p: &Path) -> u64 {
        let Ok(md) = fs::symlink_metadata(p) else {
            return 0;
        };
        if !md.is_dir() {
            return md.len();
        }
        fs::read_dir(p)
            .into_iter()
            .flatten()
            .flatten()
            .map(|de| tree_size(&de.path()))
            .sum()
    }

    /// Runs the job on the calling thread. A per-item error doesn't stop the rest; a cancel
    /// interrupts the current item (cleaned up like a failure) and skips the remaining ones.
    /// ponytail: Recycle/Delete cancel only between items; a single huge tree runs to the end.
    pub fn run(
        items: &[PathBuf],
        kind: &Kind,
        cancel: &AtomicBool,
        mut report: impl FnMut(&Progress),
    ) -> Results {
        let sizes: Vec<u64> = match kind {
            Kind::Paste { .. } => items.iter().map(PathBuf::as_path).map(tree_size).collect(),
            _ => vec![0; items.len()],
        };
        let mut pr = Progress {
            bytes_total: sizes.iter().sum(),
            items_total: items.len(),
            ..Default::default()
        };
        let mut out = Vec::new();
        for (p, size) in items.iter().zip(sizes) {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let base = pr.bytes_done;
            pr.current = ops::label(p);
            report(&pr);
            let r = match kind {
                Kind::Paste { dest, cut } => {
                    let mut done = 0u64;
                    ops::paste_item_with(p, dest, *cut, &mut |f, n| {
                        done += n;
                        pr.bytes_done = base + done.min(size);
                        pr.current = ops::label(f);
                        report(&pr);
                        !cancel.load(Ordering::Relaxed)
                    })
                }
                Kind::Recycle => ops::recycle(p).map(|_| p.clone()),
                Kind::Delete => ops::delete_permanently(p)
                    .map(|_| p.clone())
                    .map_err(|e| format!("{}: {e}", ops::label(p))),
            };
            pr.bytes_done = base + size;
            pr.items_done += 1;
            report(&pr);
            out.push(r);
        }
        out
    }

    /// Starts `run` on a worker thread. Ends with `Msg::Done`; set the flag to cancel.
    pub fn spawn(items: Vec<PathBuf>, kind: Kind) -> (Receiver<Msg>, Arc<AtomicBool>) {
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let c = Arc::clone(&cancel);
        std::thread::spawn(move || {
            let r = run(&items, &kind, &c, |p| {
                let _ = tx.send(Msg::Progress(p.clone()));
            });
            let _ = tx.send(Msg::Done(r));
        });
        (rx, cancel)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn temp(tag: &str) -> PathBuf {
            let d = std::env::temp_dir().join(format!("rwm_jobs_{}_{}", tag, std::process::id()));
            let _ = fs::remove_dir_all(&d);
            fs::create_dir_all(&d).unwrap();
            d
        }

        fn big() -> Vec<u8> {
            (0..5 * ops::CHUNK / 2).map(|i| (i % 251) as u8).collect()
        }

        /// src/{a.txt, big.bin (2.5 chunks), sub/b.txt, sub/deep/}
        fn tree(root: &Path) -> PathBuf {
            let s = root.join("src");
            fs::create_dir_all(s.join("sub").join("deep")).unwrap();
            fs::write(s.join("a.txt"), b"A").unwrap();
            fs::write(s.join("big.bin"), big()).unwrap();
            fs::write(s.join("sub").join("b.txt"), b"BB").unwrap();
            s
        }

        fn assert_tree(s: &Path) {
            assert_eq!(fs::read(s.join("a.txt")).unwrap(), b"A");
            assert!(fs::read(s.join("big.bin")).unwrap() == big());
            assert_eq!(fs::read(s.join("sub").join("b.txt")).unwrap(), b"BB");
            assert!(s.join("sub").join("deep").is_dir());
        }

        fn copy_to(dest: &Path) -> Kind {
            Kind::Paste {
                dest: dest.to_path_buf(),
                cut: false,
            }
        }

        #[test]
        fn copy_reports_increasing_progress() {
            let d = temp("copy");
            let s = tree(&d);
            let out = d.join("out");
            fs::create_dir(&out).unwrap();
            let items = [s.clone(), s.join("a.txt")];
            let mut seen = Vec::new();
            let r = run(&items, &copy_to(&out), &AtomicBool::new(false), |p| {
                seen.push(p.clone())
            });
            assert_eq!(r, [Ok(out.join("src")), Ok(out.join("a.txt"))]);
            assert_tree(&out.join("src"));
            assert_eq!(fs::read(out.join("a.txt")).unwrap(), b"A");
            assert_tree(&s);
            let total = big().len() as u64 + 1 + 2 + 1;
            assert!(seen
                .iter()
                .all(|p| p.bytes_total == total && p.items_total == 2 && p.bytes_done <= total));
            assert!(seen
                .windows(2)
                .all(|w| w[0].bytes_done <= w[1].bytes_done && w[0].items_done <= w[1].items_done));
            let last = seen.last().unwrap();
            assert_eq!((last.bytes_done, last.items_done), (total, 2));
            assert!(
                seen.iter().filter(|p| p.current == "big.bin").count() >= 4,
                "start + 3 chunks"
            );
            // Worker thread: progress messages, then one Done.
            let out2 = d.join("out2");
            fs::create_dir(&out2).unwrap();
            let (rx, _) = spawn(items.to_vec(), copy_to(&out2));
            let msgs: Vec<Msg> = rx.iter().collect();
            assert!(matches!(msgs.first(), Some(Msg::Progress(_))));
            match msgs.last() {
                Some(Msg::Done(r)) => {
                    assert_eq!(r, &[Ok(out2.join("src")), Ok(out2.join("a.txt"))])
                }
                m => panic!("{m:?}"),
            }
            assert_tree(&out2.join("src"));
            fs::remove_dir_all(&d).unwrap();
        }

        #[test]
        fn cancel_mid_copy_removes_partial_and_keeps_source() {
            let d = temp("cancel");
            let s = tree(&d);
            let out = d.join("out");
            fs::create_dir(&out).unwrap();
            let cancel = AtomicBool::new(false);
            let mut big_ticks = 0;
            let r = run(
                &[s.clone(), s.join("a.txt")],
                &copy_to(&out),
                &cancel,
                |p| {
                    if p.current == "big.bin" {
                        big_ticks += 1;
                        if big_ticks == 2 {
                            cancel.store(true, Ordering::Relaxed); // after the first chunk
                        }
                    }
                },
            );
            assert_eq!(r.len(), 1, "remaining items are skipped: {r:?}");
            assert!(r[0].as_ref().is_err_and(|e| e.contains("cancelled")));
            assert_eq!(
                fs::read_dir(&out).unwrap().count(),
                0,
                "partial copy removed"
            );
            assert_tree(&s);
            fs::remove_dir_all(&d).unwrap();
        }

        #[test]
        fn cancel_mid_cross_volume_move_keeps_source() {
            let d = temp("xvol");
            let s = tree(&d);
            let dst = d.join("moved");
            let cancel = AtomicBool::new(false);
            let r = ops::copy_then_delete_with(&s, &dst, &mut |f, n| {
                if n > 0 && f.ends_with("big.bin") {
                    cancel.store(true, Ordering::Relaxed);
                }
                !cancel.load(Ordering::Relaxed)
            });
            assert_eq!(r.unwrap_err().kind(), std::io::ErrorKind::Interrupted);
            assert!(!dst.exists());
            assert_tree(&s);
            fs::remove_dir_all(&d).unwrap();
        }

        #[test]
        fn per_item_errors_dont_stop_the_rest() {
            let d = temp("errs");
            let s = tree(&d);
            let out = d.join("out");
            fs::create_dir(&out).unwrap();
            let missing = d.join("missing");
            let no = AtomicBool::new(false);
            let r = run(
                &[missing.clone(), s.join("a.txt"), s.join("sub")],
                &copy_to(&out),
                &no,
                |_| {},
            );
            assert!(r[0].as_ref().is_err_and(|e| e.contains("missing")));
            assert_eq!(r[1..], [Ok(out.join("a.txt")), Ok(out.join("sub"))]);
            // Moving a folder into itself fails; the next item still moves.
            let into_sub = Kind::Paste {
                dest: s.join("sub"),
                cut: true,
            };
            let r = run(&[s.clone(), s.join("a.txt")], &into_sub, &no, |_| {});
            assert!(r[0].is_err());
            assert_eq!(r[1], Ok(s.join("sub").join("a.txt")));
            let r = run(&[missing, out.join("a.txt")], &Kind::Delete, &no, |_| {});
            assert!(r[0].is_err());
            assert_eq!(r[1], Ok(out.join("a.txt")));
            assert!(!out.join("a.txt").exists());
            fs::remove_dir_all(&d).unwrap();
        }
    }
}

/// Drag-and-drop rules, like Explorer's.
pub mod dnd {
    use std::path::{Component, Path, PathBuf};

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Effect {
        /// Refused, or nothing would change.
        None,
        Copy,
        Move,
    }

    /// Lowercased components: Windows paths compare case-insensitively.
    fn parts(p: &Path) -> Vec<String> {
        p.components()
            .filter(|c| !matches!(c, Component::CurDir))
            .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
            .collect()
    }

    /// The drive or UNC share of `p`.
    fn volume(p: &Path) -> Option<String> {
        match p.components().next() {
            Some(Component::Prefix(x)) => Some(x.as_os_str().to_string_lossy().to_lowercase()),
            _ => None,
        }
    }

    /// What dropping `src` onto folder `dest` does. Default: move on the same volume, copy
    /// across volumes. Ctrl forces copy, Shift forces move; with both, copy (never loses a source).
    /// `None` if `dest` is one of the items or inside one, or if a move would change nothing.
    /// ponytail: lexical paths; junctions/subst aren't resolved (the job re-checks canonically).
    pub fn drop_effect(src: &[PathBuf], dest: &Path, ctrl: bool, shift: bool) -> Effect {
        let d = parts(dest);
        if src.is_empty() || src.iter().any(|s| d.starts_with(&parts(s))) {
            return Effect::None;
        }
        let effect = if ctrl {
            Effect::Copy
        } else if shift || src.iter().all(|s| volume(s) == volume(dest)) {
            Effect::Move
        } else {
            Effect::Copy
        };
        let in_place = src
            .iter()
            .all(|s| s.parent().is_some_and(|p| parts(p) == d));
        if effect == Effect::Move && in_place {
            Effect::None
        } else {
            effect
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn eff(src: &[&str], dest: &str, ctrl: bool, shift: bool) -> Effect {
            let src: Vec<PathBuf> = src.iter().map(PathBuf::from).collect();
            drop_effect(&src, Path::new(dest), ctrl, shift)
        }

        #[test]
        fn same_volume_moves_cross_volume_copies() {
            assert_eq!(eff(&[r"C:\a\f.txt"], r"C:\b", false, false), Effect::Move);
            assert_eq!(eff(&[r"C:\a\f.txt"], r"c:\B", false, false), Effect::Move);
            assert_eq!(eff(&[r"C:\a\f.txt"], r"D:\b", false, false), Effect::Copy);
            assert_eq!(
                eff(&[r"\\srv\share\f"], r"C:\b", false, false),
                Effect::Copy
            );
            // Mixed volumes: copy, so nothing leaves its volume unexpectedly.
            assert_eq!(
                eff(&[r"C:\a\f", r"D:\g"], r"C:\b", false, false),
                Effect::Copy
            );
        }

        #[test]
        fn modifiers_force_the_effect() {
            assert_eq!(eff(&[r"C:\a\f.txt"], r"C:\b", true, false), Effect::Copy);
            assert_eq!(eff(&[r"C:\a\f.txt"], r"D:\b", false, true), Effect::Move);
            assert_eq!(eff(&[r"C:\a\f.txt"], r"C:\b", true, true), Effect::Copy);
        }

        #[test]
        fn refuses_self_and_own_subfolder() {
            for (ctrl, shift) in [(false, false), (true, false), (false, true)] {
                assert_eq!(eff(&[r"C:\a\d"], r"C:\a\d", ctrl, shift), Effect::None);
                assert_eq!(eff(&[r"C:\a\d"], r"C:\A\D\", ctrl, shift), Effect::None);
                assert_eq!(
                    eff(&[r"C:\a\d"], r"C:\a\d\sub\x", ctrl, shift),
                    Effect::None
                );
                assert_eq!(
                    eff(&[r"C:\a\f", r"C:\a\d"], r"C:\a\d\s", ctrl, shift),
                    Effect::None
                );
            }
            // A sibling sharing a name prefix is not inside.
            assert_eq!(eff(&[r"C:\a\d"], r"C:\a\d2", false, false), Effect::Move);
            assert_eq!(eff(&[], r"C:\b", false, false), Effect::None);
        }

        #[test]
        fn same_parent_is_a_no_op() {
            assert_eq!(eff(&[r"C:\a\f.txt"], r"C:\a", false, false), Effect::None);
            assert_eq!(eff(&[r"C:\a\f.txt"], r"C:\A\", false, true), Effect::None);
            // Ctrl duplicates in place ("f - Copy.txt"), as in Explorer.
            assert_eq!(eff(&[r"C:\a\f.txt"], r"C:\a", true, false), Effect::Copy);
            // Only some items already there: the others still move.
            assert_eq!(
                eff(&[r"C:\a\f", r"C:\b\g"], r"C:\a", false, false),
                Effect::Move
            );
        }
    }
}

#[cfg(test)]
mod view {
    use super::*;
    use std::time::Duration;

    #[test]
    fn format_size_units() {
        assert_eq!(format_size(0), "0 bytes");
        assert_eq!(format_size(1023), "1023 bytes");
        assert_eq!(format_size(1024), "1.0 KB");
        assert_eq!(format_size(1536), "1.5 KB");
        assert_eq!(format_size(10 * 1024), "10 KB");
        assert_eq!(format_size(5 * 1024 * 1024), "5.0 MB");
        assert_eq!(format_size(3 << 30), "3.0 GB");
        assert_eq!(format_size(u64::MAX), "16 EB");
    }

    #[test]
    fn type_label_from_extension() {
        assert_eq!(type_label("notes.txt", false), "TXT File");
        assert_eq!(type_label("a.tar.Gz", false), "GZ File");
        assert_eq!(type_label("Makefile", false), "File");
        assert_eq!(type_label(".gitignore", false), "File");
        assert_eq!(type_label("dir.txt", true), "File folder");
    }

    #[test]
    fn visible_range_cases() {
        assert_eq!(visible_range(0.0, 100.0, 20.0, 1000), 0..5); // top
        assert_eq!(visible_range(210.0, 100.0, 20.0, 1000), 10..16); // middle, partial rows
        assert_eq!(visible_range(19_900.0, 100.0, 20.0, 1000), 995..1000); // end
        assert_eq!(visible_range(50_000.0, 100.0, 20.0, 1000), 1000..1000); // stale offset
        assert_eq!(visible_range(0.0, 100.0, 20.0, 0), 0..0); // empty list
        assert_eq!(visible_range(0.0, 1000.0, 20.0, 10), 0..10); // viewport > list
        assert_eq!(visible_range(-5.0, 30.0, 20.0, 10), 0..2);
    }

    #[test]
    fn scroll_into_view_moves_minimally() {
        assert_eq!(scroll_into_view(200.0, 100.0, 20.0, 5), 100.0); // above: row at top
        assert_eq!(scroll_into_view(0.0, 100.0, 20.0, 10), 120.0); // below: row at bottom
        assert_eq!(scroll_into_view(40.0, 100.0, 20.0, 4), 40.0); // visible: stay
    }

    #[test]
    fn columns_rearrange_hide_and_extension() {
        let mut c = Columns::default();
        assert_eq!(c.order[0], SortColumn::Name);
        // Name pinned at index 0: moving it is a no-op in practice (swap with next then back).
        c.move_col(SortColumn::Size, false);
        assert_eq!(
            c.order,
            [
                SortColumn::Name,
                SortColumn::Modified,
                SortColumn::Type,
                SortColumn::Extension,
                SortColumn::Size
            ]
        );
        c.toggle_hidden(SortColumn::Type, false);
        assert!(c.hidden.contains(&SortColumn::Type));
        c.toggle_hidden(SortColumn::Type, true);
        assert!(!c.hidden.contains(&SortColumn::Type));
        // Extension sort + display.
        // Drag-rearrange: take target's slot; Name pinned; self no-op.
        c.move_col_to(SortColumn::Size, SortColumn::Modified);
        assert_eq!(c.order[1], SortColumn::Size);
        c.move_col_to(SortColumn::Size, SortColumn::Size);
        assert_eq!(c.order[1], SortColumn::Size);
        c.move_col_to(SortColumn::Name, SortColumn::Type);
        assert_eq!(c.order[0], SortColumn::Name);
        c.move_col_to(SortColumn::Type, SortColumn::Name);
        assert_eq!(c.order[0], SortColumn::Name);
        // Explicit widths: clamp on set, clear restores default/elastic.
        assert_eq!(c.width(SortColumn::Size), None);
        c.set_width(SortColumn::Size, 10.0);
        assert_eq!(c.width(SortColumn::Size), Some(MIN_COL_W));
        c.set_width(SortColumn::Size, 10_000.0);
        assert_eq!(c.width(SortColumn::Size), Some(MAX_COL_W));
        c.set_width(SortColumn::Size, 200.0);
        assert_eq!(c.width(SortColumn::Size), Some(200.0));
        c.clear_width(SortColumn::Size);
        assert_eq!(c.width(SortColumn::Size), None);
        c.set_width(SortColumn::Name, 300.0);
        assert_eq!(c.width(SortColumn::Name), Some(300.0));
        assert_eq!(clamp_col_width(f32::NAN), MIN_COL_W);
        assert_eq!(extension_of("a.TXT", false), ".txt");
        assert_eq!(extension_of("dir", true), "");
        assert_eq!(extension_of(".gitignore", false), "");
        assert_eq!(display_name("a.txt", false, true), "a.txt");
        assert_eq!(display_name("a.txt", false, false), "a");
        assert_eq!(display_name("a.tar.gz", false, false), "a.tar");
        assert_eq!(display_name(".env", false, false), ".env");
        assert_eq!(display_name("folder.txt", true, false), "folder.txt");

        let mut v = vec![
            Entry {
                name: "b.md".into(),
                path: PathBuf::from("b.md"),
                is_dir: false,
                size: 0,
                modified: None,
                hidden: false,
            },
            Entry {
                name: "a.txt".into(),
                path: PathBuf::from("a.txt"),
                is_dir: false,
                size: 0,
                modified: None,
                hidden: false,
            },
        ];
        sort_entries(&mut v, SortColumn::Extension, true);
        assert_eq!(v[0].name, "b.md"); // .md < .txt
    }
    #[test]
    fn grouping_and_type_select() {
        let entry = |name: &str, size| Entry {
            name: name.into(),
            path: PathBuf::from(name),
            is_dir: false,
            size,
            modified: None,
            hidden: false,
        };
        let mut v = vec![
            entry("beta.txt", 3_000),
            entry("Alpha.txt", 4),
            entry("apple.md", 5),
        ];
        assert_eq!(find_prefix(&v, "a", None), Some(1));
        assert_eq!(find_prefix(&v, "A", Some(1)), Some(2));
        assert_eq!(find_prefix(&v, "a", Some(2)), Some(1));
        assert_eq!(find_prefix(&v, "zz", None), None);
        sort_grouped(&mut v, GroupBy::Type, SortColumn::Name, true);
        assert_eq!(
            v.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
            ["apple.md", "Alpha.txt", "beta.txt"]
        );
        assert_eq!(
            grouped_rows(&v, GroupBy::Type)
                .iter()
                .map(|(i, _)| *i)
                .collect::<Vec<_>>(),
            [None, Some(0), None, Some(1), Some(2)]
        );
        sort_grouped(&mut v, GroupBy::Size, SortColumn::Name, true);
        assert_eq!(v[0].name, "Alpha.txt");
        assert_eq!(v[2].name, "beta.txt");
        assert_eq!(grouped_rows(&v, GroupBy::None).len(), v.len());
    }

    #[test]
    fn visual_order_ltr_passthrough() {
        assert_eq!(
            visual_order("C:\\Users\\bob\\notes.txt"),
            "C:\\Users\\bob\\notes.txt"
        );
        assert_eq!(visual_order("plain"), "plain");
        assert_eq!(visual_order(""), "");
    }

    #[test]
    fn visual_order_shapes_rtl_word() {
        // پوښه: پ و ش ه — و right-joins so ش+ه connect; visual order reversed.
        let v = visual_order("پوشه");
        let chars: Vec<char> = v.chars().collect();
        assert_eq!(chars.len(), 4, "{v:?}");
        assert_eq!(chars[0], '\u{FEEA}'); // ه final (after ش initial)
        assert_eq!(chars[1], '\u{FEB7}'); // ش initial
                                          // و isolated (right-joiner, no following join); پ final after و? و never joins forward.
        assert_eq!(chars[2], '\u{FEED}'); // و isolated
        assert_eq!(chars[3], '\u{FB58}'); // پ initial (joins forward to و)
    }

    #[test]
    fn visual_order_double_joining_medial() {
        // علی: ع initial after ل? ل joins forward to ی: ع(initial) ل(initial->medial) ی(final)
        let v = visual_order("علی");
        let chars: Vec<char> = v.chars().collect();
        assert_eq!(chars, vec!['\u{FBFD}', '\u{FEE0}', '\u{FECB}'], "{v:?}");
    }

    #[test]
    fn visual_order_mixed_path_and_display_path() {
        let p = Path::new("C:\\Users\\علی");
        let d = display_path(p);
        assert!(d.starts_with("C:\\Users\\"), "{d}");
        assert_eq!(d.split('\\').count(), 3);
        // RTL word with space: both words RTL, paragraph RTL -> second word first.
        let v = visual_order("پوشه جدید");
        assert_eq!(v.chars().count(), 9, "{v:?}");
        let words: Vec<&str> = v.split(' ').collect();
        assert_eq!(words.len(), 2, "{v:?}");
    }

    #[test]
    fn visual_order_icon_names() {
        let folder = visual_order(&display_name("پوشه جدید", true, true));
        assert_ne!(folder, "پوشه جدید");
        assert_eq!(folder.chars().count(), 9);
        let file = visual_order(&display_name("علی.txt", false, false));
        assert_eq!(file, visual_order("علی"));
    }

    #[test]
    fn visual_order_digits_stay_ltr() {
        assert_eq!(visual_order("file123"), "file123");
        // Arabic-Indic digits are LTR-class: order preserved inside (rare in paths).
        let v = visual_order("\u{667}\u{668}");
        assert_eq!(v, "\u{667}\u{668}");
    }

    #[test]
    fn selection_on_right_click_rule() {
        let sel = BTreeSet::from([1, 3, 4]);
        assert_eq!(
            selection_on_right_click(&sel, Some(3)),
            sel,
            "selected: kept"
        );
        assert_eq!(selection_on_right_click(&sel, Some(2)), BTreeSet::from([2]));
        assert_eq!(selection_on_right_click(&sel, None), BTreeSet::new());
        let none = BTreeSet::new();
        assert_eq!(
            selection_on_right_click(&none, Some(0)),
            BTreeSet::from([0])
        );
        assert_eq!(selection_on_right_click(&none, None), none);
    }

    #[test]
    fn range_select_both_directions() {
        assert_eq!(range_select(2, 5).collect::<Vec<_>>(), [2, 3, 4, 5]);
        assert_eq!(range_select(5, 2).collect::<Vec<_>>(), [2, 3, 4, 5]);
        assert_eq!(range_select(3, 3).collect::<Vec<_>>(), [3]);
    }

    #[test]
    fn format_time_utc() {
        let at = |s| SystemTime::UNIX_EPOCH + Duration::from_secs(s);
        let g = Calendar::Gregorian;
        assert_eq!(
            format_time(SystemTime::UNIX_EPOCH, 0, g),
            "1970-01-01 00:00"
        );
        assert_eq!(
            format_time(at(951_782_400 + 13 * 3600 + 7 * 60), 0, g),
            "2000-02-29 13:07"
        );
        assert_eq!(format_time(at(1_704_067_199), 0, g), "2023-12-31 23:59");
        assert_eq!(
            format_time(SystemTime::UNIX_EPOCH - Duration::from_secs(60), 0, g),
            "1969-12-31 23:59"
        );
        assert_eq!(
            format_time(SystemTime::UNIX_EPOCH, 5 * 3600 + 30 * 60, g),
            "1970-01-01 05:30"
        );
        assert_eq!(
            format_time(SystemTime::UNIX_EPOCH, -3600, g),
            "1969-12-31 23:00"
        );
    }

    #[test]
    fn format_time_hijri_known_dates() {
        let at = |s| SystemTime::UNIX_EPOCH + Duration::from_secs(s);
        let h = Calendar::Hijri;
        assert_eq!(
            format_time(SystemTime::UNIX_EPOCH, 0, h),
            "1389-10-22 AH 00:00"
        );
        // 2024-01-01 UTC is 19 Jumada al-thani 1445 AH (tabular).
        assert_eq!(format_time(at(1_704_067_200), 0, h), "1445-06-19 AH 00:00");
        assert_eq!(format_time(at(1_704_067_199), 0, h), "1445-06-18 AH 23:59");
        // Ramadan 1445 began 2024-03-11 (tabular).
        let leap_start = 1_710_115_200u64; // 2024-03-11 00:00 UTC
        assert_eq!(
            format_time(at(leap_start), 0, Calendar::Gregorian),
            "2024-03-11 00:00"
        );
        assert_eq!(format_time(at(leap_start), 0, h), "1445-09-01 AH 00:00");
        // Offset shifts the day, not the calendar math.
        assert_eq!(format_time(at(leap_start), -3600, h), "1445-08-29 AH 23:00");
        assert_eq!(
            format_time(SystemTime::UNIX_EPOCH - Duration::from_secs(60), 0, h),
            "1389-10-21 AH 23:59"
        );
    }

    #[test]
    fn hijri_epoch_and_leap_day() {
        // 1 Muharram 1 AH = JD 1948440 = unix day -492148 (622-07-19 proleptic Gregorian).
        assert_eq!(hijri_ymd(-492_148), (1, 1, 1));
        assert_eq!(gregorian_ymd(-492_148), (622, 7, 19));
        // Day before Ramadan 1445: last day of Sha'ban (1445 is a leap year).
        let d = 1_710_115_200u64 / 86400 - 1;
        assert_eq!(hijri_ymd(d as i64), (1445, 8, 29));
        assert_eq!(gregorian_ymd(d as i64), (2024, 3, 10));
        // 1444 had 354 days: 29 Dhu al-Hijjah preceded 1 Muharram 1445.
        assert_eq!(hijri_ymd(19_556), (1444, 12, 29)); // 2023-07-18
        assert_eq!(hijri_ymd(19_557), (1445, 1, 1)); // 2023-07-19
    }
}

#[cfg(test)]
mod history {
    use super::*;

    fn p(s: &str) -> Location {
        Location::Dir(PathBuf::from(s))
    }

    #[test]
    fn push_back_forward() {
        let mut h = History::new(p("a"));
        assert!(!h.can_back() && !h.can_forward());
        assert_eq!(h.back(), None);
        assert_eq!(h.forward(), None);
        h.push(p("b"));
        h.push(p("c"));
        assert_eq!(h.current(), &p("c"));
        assert_eq!(h.back(), Some(&p("b")));
        assert_eq!(h.back(), Some(&p("a")));
        assert_eq!(h.back(), None);
        assert_eq!(h.current(), &p("a"));
        assert!(h.can_forward());
        assert_eq!(h.forward(), Some(&p("b")));
        assert_eq!(h.forward(), Some(&p("c")));
        assert_eq!(h.forward(), None);
        assert_eq!(h.current(), &p("c"));
    }

    #[test]
    fn push_truncates_forward() {
        let mut h = History::new(p("a"));
        h.push(p("b"));
        h.push(p("c"));
        h.back();
        h.back();
        h.push(p("x"));
        assert!(!h.can_forward());
        assert_eq!(h.forward(), None);
        assert_eq!(h.current(), &p("x"));
        assert_eq!(h.back(), Some(&p("a")));
        assert_eq!(h.back(), None);
    }

    #[test]
    fn push_same_is_noop() {
        let mut h = History::new(p("a"));
        h.push(p("b"));
        h.back();
        h.push(p("a"));
        assert!(h.can_forward(), "re-pushing current must not clear forward");
        assert!(!h.can_back());
    }

    #[test]
    fn this_pc_in_push_back_forward() {
        let mut h = History::new(Location::ThisPc);
        h.push(Location::ThisPc);
        assert!(!h.can_back(), "pushing This PC onto itself is a no-op");
        h.push(p("C:\\"));
        h.push(Location::ThisPc);
        h.push(p("D:\\"));
        assert_eq!(h.back(), Some(&Location::ThisPc));
        assert_eq!(h.back(), Some(&p("C:\\")));
        assert_eq!(h.back(), Some(&Location::ThisPc));
        assert_eq!(h.back(), None);
        assert_eq!(h.forward(), Some(&p("C:\\")));
        assert_eq!(h.forward(), Some(&Location::ThisPc));
        h.push(p("E:\\"));
        assert!(!h.can_forward());
        assert_eq!(h.back(), Some(&Location::ThisPc));
    }

    #[test]
    fn up_from_root_is_this_pc() {
        assert_eq!(p("C:\\").parent(), Some(Location::ThisPc));
        assert_eq!(p("C:\\Users\\bob").parent(), Some(p("C:\\Users")));
        assert_eq!(p("C:\\Users").parent(), Some(p("C:\\")));
        assert_eq!(Location::ThisPc.parent(), None);
        assert_eq!(Location::ThisPc.to_string(), "This PC");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rwm_test_{}_{}", tag, std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn names(v: &[Entry]) -> Vec<&str> {
        v.iter().map(|e| e.name.as_str()).collect()
    }

    #[test]
    fn lists_contents() {
        let d = temp("list");
        fs::create_dir(d.join("sub")).unwrap();
        fs::write(d.join("a.txt"), b"hello").unwrap();
        let mut v = list_dir(&d, true).unwrap();
        sort_entries(&mut v, SortColumn::Name, true);
        assert_eq!(names(&v), ["sub", "a.txt"]);
        assert!(v[0].is_dir && !v[1].is_dir);
        assert_eq!(v[1].size, 5);
        assert_eq!(v[1].path, d.join("a.txt"));
        assert!(v[1].modified.is_some());
        assert_eq!(v[1].type_name(), "TXT File");
        assert_eq!(v[0].type_name(), "File folder");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn hidden_filtering() {
        let d = temp("hidden");
        fs::write(d.join("shown.txt"), b"").unwrap();
        let h = d.join(".secret");
        fs::write(&h, b"").unwrap();
        #[cfg(windows)]
        assert!(std::process::Command::new("attrib")
            .arg("+h")
            .arg(&h)
            .status()
            .unwrap()
            .success());
        let mut all = list_dir(&d, true).unwrap();
        sort_entries(&mut all, SortColumn::Name, true);
        assert_eq!(names(&all), [".secret", "shown.txt"]);
        assert!(all[0].hidden && !all[1].hidden);
        assert_eq!(names(&list_dir(&d, false).unwrap()), ["shown.txt"]);
        #[cfg(windows)]
        let _ = std::process::Command::new("attrib")
            .arg("-h")
            .arg(&h)
            .status();
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn folders_first_every_column_both_directions() {
        let d = temp("sort");
        for n in ["Zeta", "alpha", "Mid"] {
            fs::create_dir(d.join(n)).unwrap();
        }
        fs::write(d.join("b.txt"), b"12345").unwrap();
        fs::write(d.join("A.rs"), b"1").unwrap();
        fs::write(d.join("c.md"), b"123").unwrap();
        let base = list_dir(&d, true).unwrap();
        for col in [
            SortColumn::Name,
            SortColumn::Modified,
            SortColumn::Type,
            SortColumn::Size,
        ] {
            for asc in [true, false] {
                let mut v = base.clone();
                sort_entries(&mut v, col, asc);
                assert!(
                    v[..3].iter().all(|e| e.is_dir),
                    "{col:?} {asc}: {:?}",
                    names(&v)
                );
                assert!(
                    v[3..].iter().all(|e| !e.is_dir),
                    "{col:?} {asc}: {:?}",
                    names(&v)
                );
            }
        }
        let mut v = base.clone();
        sort_entries(&mut v, SortColumn::Name, true);
        assert_eq!(names(&v), ["alpha", "Mid", "Zeta", "A.rs", "b.txt", "c.md"]);
        sort_entries(&mut v, SortColumn::Name, false);
        assert_eq!(names(&v), ["Zeta", "Mid", "alpha", "c.md", "b.txt", "A.rs"]);
        sort_entries(&mut v, SortColumn::Size, true);
        assert_eq!(names(&v[3..]), ["A.rs", "c.md", "b.txt"]);
        sort_entries(&mut v, SortColumn::Size, false);
        assert_eq!(names(&v[3..]), ["b.txt", "c.md", "A.rs"]);
        sort_entries(&mut v, SortColumn::Type, true);
        assert_eq!(names(&v[3..]), ["c.md", "A.rs", "b.txt"]);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn unreadable_path_is_err() {
        let d = std::env::temp_dir().join("rwm_definitely_missing_dir_xyz");
        assert!(list_dir(&d, true).is_err());
        let f = temp("notdir");
        fs::write(f.join("file"), b"").unwrap();
        assert!(list_dir(&f.join("file"), true).is_err());
        fs::remove_dir_all(&f).unwrap();
    }

    #[test]
    fn known_folders_under_profile() {
        if let Some(home) = std::env::var_os("USERPROFILE") {
            for (_, p) in known_folders() {
                assert!(p.starts_with(&home) && p.is_dir());
            }
        }
    }

    #[test]
    fn preview_kind_by_extension() {
        for n in [
            "a.PNG", "b.jpg", "c.jpeg", "d.gif", "e.bmp", "f.webp", "g.ico", "h.tif", "i.tiff",
            "j.avif",
        ] {
            assert_eq!(preview_kind(n), PreviewKind::Image, "{n}");
        }
        for n in [
            "a.txt", "b.MD", "c.log", "d.rs", "e.toml", "f.json", "g.xml", "h.html", "i.css",
            "j.js", "k.ts", "l.py", "m.c", "n.cpp", "o.h", "p.csv", "q.ini", "r.yaml", "s.yml",
        ] {
            assert_eq!(preview_kind(n), PreviewKind::Text, "{n}");
        }
    }

    #[test]
    fn preview_kind_other() {
        for n in ["a.exe", "b.zip", "noext", ".gitignore", "archive.tar.gz"] {
            assert_eq!(preview_kind(n), PreviewKind::Other, "{n}");
        }
        assert_eq!(preview_kind("photo.JPG"), PreviewKind::Image);
    }

    #[test]
    fn read_text_preview_caps_and_lossy() {
        let d = temp("preview");
        let f = d.join("big.txt");
        fs::write(&f, vec![b'a'; 100]).unwrap();
        assert_eq!(read_text_preview(&f, 10).unwrap().len(), 10);
        assert_eq!(read_text_preview(&f, 1000).unwrap().len(), 100);
        let bin = d.join("bin.dat");
        fs::write(&bin, [0xff, 0xfe, b'a']).unwrap();
        let s = read_text_preview(&bin, 100).unwrap();
        assert!(s.contains('a'));
        assert!(read_text_preview(&d.join("missing"), 10).is_err());
        fs::remove_dir_all(&d).unwrap();
    }
}
