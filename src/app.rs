//! UI: toolbar (navigation + address bar + view switch), sidebar, file views, status bar.

mod preview;
pub(crate) mod theme;

use crate::fs_ops::dnd::{drop_effect, Effect};
use crate::fs_ops::{self, jobs, ops, Columns, Entry, History, Location, SortColumn};
use crate::win;
use eframe::egui::{self, Key, Modifiers};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::Duration;

/// Session-wide shell icon textures, shared by all tabs.
type Icons = win::IconCache<egui::TextureHandle>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Details,
    List,
    Icons,
}

/// Row height of the Details and List views; fixed so only visible rows are drawn.
const ROW_H: f32 = 20.0;
/// Icons view tile size.
const ICON: egui::Vec2 = egui::Vec2::new(96.0, 84.0);

/// Source of per-tab ids that salt each tab's scroll area.
static NEXT_TAB_ID: AtomicU64 = AtomicU64::new(0);

/// Inline F2 rename in progress. `select` = chars to pre-select on the first frame.
struct Rename {
    path: PathBuf,
    text: String,
    select: Option<usize>,
}

/// A running paste/delete on a worker thread.
struct Job {
    verb: &'static str,
    rx: Receiver<jobs::Msg>,
    cancel: Arc<AtomicBool>,
    progress: jobs::Progress,
}

/// Per-tab state: path, history, view, selection and search.
struct Tab {
    id: u64,
    history: History,
    entries: Vec<Entry>,
    selected: BTreeSet<usize>,
    anchor: Option<usize>,
    cursor: Option<usize>,
    scroll_to_cursor: bool,
    /// Offset to apply to the file view next frame.
    scroll_set: Option<f32>,
    /// Last frame's file-view scroll offset and viewport size.
    scroll_y: f32,
    view_h: f32,
    view_w: f32,
    view: View,
    sort: (SortColumn, bool),
    group: fs_ops::GroupBy,
    type_prefix: String,
    type_at: Option<std::time::Instant>,
    columns: Columns,
    show_ext: bool,
    calendar: fs_ops::Calendar,
    preview: bool,
    preview_cache: preview::Cache,
    show_hidden: bool,
    icon_cols: usize,
    address: String,
    status: String,
    quick: Vec<(&'static str, PathBuf)>,
    drives: Vec<PathBuf>,
    /// This PC tiles; label and space stream in from `tiles_rx`.
    tiles: Vec<win::Drive>,
    tiles_rx: Option<Receiver<win::Drive>>,
    rename: Option<Rename>,
    confirm_delete: Option<Vec<PathBuf>>,
    /// Search query; non-blank means `entries` holds search results.
    search: String,
    /// Running search: result stream + cancel flag.
    search_job: Option<(Receiver<Entry>, Arc<AtomicBool>)>,
    focus_search: bool,
    job: Option<Job>,
    /// "Open in new tab" request for the App to carry out.
    new_tab: Option<Location>,
}

impl Tab {
    fn new(start: Location) -> Self {
        let mut app = Self {
            id: NEXT_TAB_ID.fetch_add(1, Ordering::Relaxed),
            history: History::new(start),
            entries: Vec::new(),
            selected: BTreeSet::new(),
            anchor: None,
            cursor: None,
            scroll_to_cursor: false,
            scroll_set: None,
            scroll_y: 0.0,
            view_h: 0.0,
            view_w: 0.0,
            view: View::Details,
            sort: (SortColumn::Name, true),
            group: fs_ops::GroupBy::None,
            type_prefix: String::new(),
            type_at: None,
            columns: Columns::default(),
            show_ext: true,
            calendar: fs_ops::Calendar::default(),
            preview: true,
            preview_cache: preview::Cache::default(),
            show_hidden: false,
            icon_cols: 1,
            address: String::new(),
            status: String::new(),
            quick: fs_ops::known_folders(),
            drives: win::drives(),
            tiles: Vec::new(),
            tiles_rx: None,
            rename: None,
            confirm_delete: None,
            search: String::new(),
            search_job: None,
            focus_search: false,
            job: None,
            new_tab: None,
        };
        app.refresh();
        app
    }
}

/// Details header being dragged to a new position.
struct ColDrag(SortColumn);

/// Internal drag payload: the dragged items.
struct Drag(Vec<PathBuf>);

/// An Explorer drag over the window.
struct ExtDrag {
    /// Pointer in window points; `None` if unknown.
    pos: Option<egui::Pos2>,
    files: Vec<PathBuf>,
    /// Released this frame.
    dropped: bool,
}

/// This frame's drag-and-drop state, shared by every drop target.
#[derive(Default)]
struct DropState {
    ctrl: bool,
    shift: bool,
    ext: Option<ExtDrag>,
    /// Some drop target is under the pointer.
    over: bool,
    /// The drop to carry out after drawing: (items, destination folder, effect).
    drop: Option<(Vec<PathBuf>, PathBuf, Effect)>,
}

impl DropState {
    /// Modifiers and any Explorer drag. Window points come from the screen cursor because
    /// Windows sends no mouse moves while another app drags over the window.
    fn new(ctx: &egui::Context) -> Self {
        let (m, hovered, dropped, inner) = ctx.input(|i| {
            (
                i.modifiers,
                i.raw
                    .hovered_files
                    .iter()
                    .filter_map(|f| f.path.clone())
                    .collect::<Vec<_>>(),
                i.raw
                    .dropped_files
                    .iter()
                    .map(|f| f.path().to_path_buf())
                    .collect::<Vec<_>>(),
                i.viewport().inner_rect,
            )
        });
        let files = if !dropped.is_empty() {
            Some((dropped, true))
        } else if !hovered.is_empty() {
            Some((hovered, false))
        } else {
            None
        };
        let ppp = ctx.pixels_per_point();
        let ext = files.map(|(files, dropped)| ExtDrag {
            pos: win::cursor_pos()
                .zip(inner)
                .map(|((x, y), r)| egui::pos2(x as f32 / ppp, y as f32 / ppp) - r.min.to_vec2()),
            files,
            dropped,
        });
        Self {
            ctrl: m.ctrl,
            shift: m.shift,
            ext,
            ..Default::default()
        }
    }
}

/// Makes `r` a drop target for folder `dest`: highlight, cursor and hint while items are held
/// over it; the drop is recorded on release. Explorer drops always copy.
fn drop_target(ui: &egui::Ui, r: &egui::Response, dest: &Path, ds: &mut DropState) {
    let rect = r.interact_rect;
    let (items, released, ctrl, shift, pos) = match r.dnd_hover_payload::<Drag>() {
        Some(p) => {
            let released = r.dnd_release_payload::<Drag>().is_some();
            let pos = ui.ctx().pointer_latest_pos();
            (p.0.clone(), released, ds.ctrl, ds.shift, pos)
        }
        None => match &ds.ext {
            Some(x) if x.pos.is_some_and(|p| rect.contains(p)) => {
                (x.files.clone(), x.dropped, true, false, x.pos)
            }
            _ => return,
        },
    };
    ds.over = true;
    let effect = drop_effect(&items, dest, ctrl, shift);
    let (cursor, verb) = match effect {
        Effect::None => return ui.ctx().set_cursor_icon(egui::CursorIcon::NoDrop),
        Effect::Copy => (egui::CursorIcon::Copy, "Copy to"),
        Effect::Move => (egui::CursorIcon::Move, "Move to"),
    };
    if released {
        ds.drop = Some((items, dest.to_path_buf(), effect));
        return;
    }
    ui.ctx().set_cursor_icon(cursor);
    let stroke = egui::Stroke::new(2.0, ui.visuals().selection.bg_fill);
    ui.painter()
        .rect_stroke(rect, 2.0, stroke, egui::StrokeKind::Inside);
    let Some(p) = pos else { return };
    let text = format!("{verb} {}", tab_title(&Location::Dir(dest.to_path_buf())));
    egui::Area::new(egui::Id::unique("drop_hint"))
        .order(egui::Order::Tooltip)
        .fixed_pos(p + egui::vec2(16.0, 16.0))
        .interactable(false)
        .show(ui.ctx(), |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| ui.label(text));
        });
}

/// Item `i` is a drag source and, if a folder, a drop target.
fn dnd_item(
    ui: &egui::Ui,
    r: &egui::Response,
    i: usize,
    e: &Entry,
    drag: &mut Option<usize>,
    ds: &mut DropState,
) {
    if r.drag_started() {
        *drag = Some(i);
    }
    if e.is_dir {
        drop_target(ui, r, &e.path, ds);
    }
}

fn glyph(e: &Entry) -> &'static str {
    if e.is_dir {
        "🗀"
    } else {
        "🗋"
    }
}

/// Paints the shell icon for `key` in `rect`; the glyph stands in while it loads or if it failed.
fn icon(
    ui: &egui::Ui,
    icons: &mut Icons,
    key: win::IconKey,
    rect: egui::Rect,
    glyph: &str,
    color: egui::Color32,
) {
    match icons.get(key) {
        Some(t) => {
            let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
            ui.painter().image(t.id(), rect, uv, egui::Color32::WHITE);
        }
        None => {
            let font = egui::FontId::proportional(rect.height());
            let c = egui::Align2::CENTER_CENTER;
            ui.painter().text(rect.center(), c, glyph, font, color);
        }
    }
}

/// Icons-view cell: the file's thumbnail when it has one, else its shell icon.
fn thumb_or_icon(
    ui: &egui::Ui,
    thumbs: &mut preview::Thumbs,
    icons: &mut Icons,
    e: &Entry,
    slot: egui::Rect,
    color: egui::Color32,
) {
    let thumb = (!e.is_dir && fs_ops::preview_kind(&e.name) == fs_ops::PreviewKind::Image)
        .then(|| thumbs.get(&e.path))
        .flatten();
    match thumb {
        Some(t) => {
            let rect =
                egui::Rect::from_center_size(slot.center(), preview::fit_size(t.size, slot.size()));
            ui.painter().image(
                t.tex.id(),
                rect,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
        }
        None => {
            let key = (win::IconSource::for_file(&e.path, e.is_dir), true);
            let sq = egui::Rect::from_center_size(
                slot.center(),
                egui::Vec2::splat(slot.height().min(48.0)),
            );
            icon(ui, icons, key, sq, glyph(e), color);
        }
    }
}
/// Details/List name cell: small shell icon, then the name.
fn name_cell(
    ui: &egui::Ui,
    icons: &mut Icons,
    c: egui::Rect,
    e: &Entry,
    fg: egui::Color32,
    show_ext: bool,
) {
    let slot = egui::Rect::from_center_size(
        c.left_center() + egui::vec2(INSET + 8.0, 0.0),
        egui::Vec2::splat(16.0),
    );
    let key = (win::IconSource::for_file(&e.path, e.is_dir), false);
    icon(ui, icons, key, slot, glyph(e), fg);
    cell(
        ui,
        c.with_min_x(c.left() + 20.0),
        fs_ops::display_name(&e.name, e.is_dir, show_ext),
        fg,
        false,
    );
}

/// Allocates one full-width row and paints its background; returns (rect, response, text color).
fn row(ui: &mut egui::Ui, sel: bool, stripe: bool) -> (egui::Rect, egui::Response, egui::Color32) {
    let size = egui::vec2(ui.available_width(), ROW_H);
    let (rect, r) = ui.allocate_exact_size(size, egui::Sense::click_and_drag());
    let v = ui.visuals();
    let bg = if sel {
        v.selection.bg_fill
    } else if r.hovered() {
        v.widgets.hovered.weak_bg_fill
    } else if stripe {
        v.faint_bg_color
    } else {
        egui::Color32::TRANSPARENT
    };
    ui.painter().rect_filled(rect, 2.0, bg);
    if sel || r.has_focus() {
        ui.painter().rect_stroke(
            rect,
            2.0,
            if sel {
                v.selection.stroke
            } else {
                v.widgets.hovered.bg_stroke
            },
            egui::StrokeKind::Inside,
        );
    }
    let fg = if sel {
        v.selection.stroke.color
    } else {
        v.text_color()
    };
    (rect, r, fg)
}

/// Paints `text` inside `cell`, clipped to it; `right` aligns to the right edge.
fn cell(ui: &egui::Ui, cell: egui::Rect, text: String, color: egui::Color32, right: bool) {
    let (pos, align) = if right {
        (
            cell.right_center() - egui::vec2(INSET, 0.0),
            egui::Align2::RIGHT_CENTER,
        )
    } else {
        (
            cell.left_center() + egui::vec2(INSET, 0.0),
            egui::Align2::LEFT_CENTER,
        )
    };
    let font = egui::TextStyle::Body.resolve(ui.style());
    ui.painter()
        .with_clip_rect(cell.intersect(ui.clip_rect()))
        .text(pos, align, fs_ops::visual_order(&text), font, color);
}

/// Details columns as (sort key, header, width); `None` is the search Folder column.
/// Name takes whatever width the fixed columns leave.
fn columns(
    width: f32,
    in_search: bool,
    layout: &Columns,
) -> Vec<(Option<SortColumn>, &'static str, f32)> {
    let mut out: Vec<(Option<SortColumn>, &'static str, f32)> = Vec::new();
    for &col in &layout.order {
        if col != SortColumn::Name && layout.hidden.contains(&col) {
            continue;
        }
        let w = layout.width(col).unwrap_or(match col {
            SortColumn::Name => 0.0,
            SortColumn::Modified => 130.0,
            SortColumn::Type => 130.0,
            SortColumn::Extension => 90.0,
            SortColumn::Size => 90.0,
        });
        out.push((Some(col), col.label(), w));
    }
    if in_search {
        let n = out
            .iter()
            .position(|x| x.0 == Some(SortColumn::Name))
            .unwrap_or(out.len());
        out.insert(n + 1, (None, "Folder", 260.0));
    }
    let mut fixed: f32 = out.iter().map(|x| x.2).sum();
    if fixed > width - 150.0 && width > 0.0 {
        for x in &mut out {
            if x.0.is_some() {
                x.2 = (x.2 * 0.7).max(40.0);
            }
        }
        fixed = out.iter().map(|x| x.2).sum();
    }
    // Name is elastic unless the user dragged it (explicit width wins).
    if layout.width(SortColumn::Name).is_none() {
        for x in &mut out {
            if x.0 == Some(SortColumn::Name) {
                x.2 = (width - fixed).max(150.0);
            }
        }
    }
    out
}

/// A context-menu choice; applied after drawing.
enum Act {
    Open,
    OpenTab,
    Cut,
    Copy,
    Delete,
    Rename,
    CopyPath,
    Properties,
    More,
    View(View),
    Sort(SortColumn),
    Group(fs_ops::GroupBy),
    MoveCol(SortColumn, bool),
    ToggleCol(SortColumn, bool),
    ToggleExt(bool),
    Paste,
    NewFolder,
    Refresh,
    FolderProperties,
    DriveOpen(PathBuf),
    DriveOpenTab(PathBuf),
    DriveMore(PathBuf),
    DriveProperties(PathBuf),
    DriveCopyPath(PathBuf),
}

fn menu_item(ui: &mut egui::Ui, label: &str, keys: &str, a: Act, act: &mut Option<Act>) {
    if ui
        .add(egui::Button::new(label).shortcut_text(keys))
        .clicked()
    {
        *act = Some(a);
    }
}

/// Right-click menu of an item; it acts on the selection.
fn item_menu(ui: &mut egui::Ui, is_dir: bool, act: &mut Option<Act>) {
    menu_item(ui, "Open", "Enter", Act::Open, act);
    if is_dir {
        menu_item(ui, "Open in new tab", "", Act::OpenTab, act);
    }
    ui.separator();
    menu_item(ui, "Cut", "Ctrl+X", Act::Cut, act);
    menu_item(ui, "Copy", "Ctrl+C", Act::Copy, act);
    menu_item(ui, "Delete", "Del", Act::Delete, act);
    menu_item(ui, "Rename", "F2", Act::Rename, act);
    menu_item(ui, "Copy as path", "", Act::CopyPath, act);
    ui.separator();
    menu_item(ui, "Properties", "Alt+Enter", Act::Properties, act);
    menu_item(ui, "Show more options", "Shift+F10", Act::More, act);
}

/// Right-click menu of the folder background.
fn folder_menu(
    ui: &mut egui::Ui,
    view: View,
    sort: SortColumn,
    group: fs_ops::GroupBy,
    layout: &Columns,
    show_ext: bool,
    act: &mut Option<Act>,
) {
    ui.menu_button("View", |ui| {
        for (v, label) in [
            (View::Details, "Details"),
            (View::List, "List"),
            (View::Icons, "Large icons"),
        ] {
            if ui.radio(view == v, label).clicked() {
                *act = Some(Act::View(v));
            }
        }
    });
    ui.menu_button("Sort by", |ui| {
        for c in SortColumn::ALL {
            if ui.radio(sort == c, c.label()).clicked() {
                *act = Some(Act::Sort(c));
            }
        }
    });
    ui.menu_button("Group by", |ui| {
        for g in fs_ops::GroupBy::ALL {
            if ui.radio(group == g, g.label()).clicked() {
                *act = Some(Act::Group(g));
            }
        }
    });
    ui.menu_button("Columns", |ui| {
        ui.label(egui::RichText::new("Show").small().weak());
        let mut se = show_ext;
        if ui.checkbox(&mut se, "File extensions").changed() {
            *act = Some(Act::ToggleExt(se));
        }
        for &col in &SortColumn::ALL {
            if col == SortColumn::Name {
                continue;
            }
            let mut on = !layout.hidden.contains(&col);
            if ui.checkbox(&mut on, col.label()).changed() {
                *act = Some(Act::ToggleCol(col, on));
            }
        }
        ui.separator();
        ui.label(egui::RichText::new("Order").small().weak());
        for &col in &layout.order {
            if col == SortColumn::Name {
                continue;
            }
            ui.horizontal(|ui| {
                ui.label(col.label());
                if ui.small_button("◀").clicked() {
                    *act = Some(Act::MoveCol(col, false));
                }
                if ui.small_button("▶").clicked() {
                    *act = Some(Act::MoveCol(col, true));
                }
            });
        }
    });
    ui.separator();
    menu_item(ui, "Paste", "Ctrl+V", Act::Paste, act);
    menu_item(ui, "New folder", "Ctrl+Shift+N", Act::NewFolder, act);
    menu_item(ui, "Refresh", "F5", Act::Refresh, act);
    ui.separator();
    menu_item(ui, "Properties", "Alt+Enter", Act::FolderProperties, act);
}

/// Right-click menu for a drive root or a quick-access folder.
fn location_menu(ui: &mut egui::Ui, root: &Path, act: &mut Option<Act>) {
    ui.label(egui::RichText::new(root.display().to_string()).weak());
    ui.separator();
    menu_item(ui, "Open", "Enter", Act::DriveOpen(root.to_path_buf()), act);
    menu_item(
        ui,
        "Open in new tab",
        "",
        Act::DriveOpenTab(root.to_path_buf()),
        act,
    );
    menu_item(
        ui,
        "Copy as path",
        "",
        Act::DriveCopyPath(root.to_path_buf()),
        act,
    );
    ui.separator();
    menu_item(
        ui,
        "Properties",
        "Alt+Enter",
        Act::DriveProperties(root.to_path_buf()),
        act,
    );
    menu_item(
        ui,
        "Show more options",
        "Shift+F10",
        Act::DriveMore(root.to_path_buf()),
        act,
    );
}

/// Right-click on item `i`: noted for the selection rule, then its menu.
fn item_context(
    r: &egui::Response,
    i: usize,
    is_dir: bool,
    right: &mut Option<Option<usize>>,
    act: &mut Option<Act>,
) {
    if r.secondary_clicked() {
        *right = Some(Some(i));
    }
    r.context_menu(|ui| item_menu(ui, is_dir, act));
}

/// Records a click (false) or double-click (true) on item `i`.
fn hit(r: &egui::Response, i: usize, ev: &mut Option<(usize, bool)>) {
    if r.double_clicked() {
        *ev = Some((i, true));
    } else if r.clicked() {
        *ev = Some((i, false));
    }
}

/// Inline rename editor. Returns `Some(commit)` once it loses focus (Escape cancels).
fn rename_box(ui: &mut egui::Ui, rn: &mut Rename, rect: Option<egui::Rect>) -> Option<bool> {
    let id = egui::Id::unique("rename_box");
    let te = egui::TextEdit::singleline(&mut rn.text)
        .id(id)
        .desired_width(rect.map_or(240.0, |r| r.width()));
    let r = match rect {
        Some(rect) => ui.put(rect, te),
        None => ui.add(te),
    };
    if let Some(n) = rn.select.take() {
        r.request_focus();
        if let Some(mut s) = egui::text_edit::TextEditState::load(ui.ctx(), id) {
            let range = egui::text::CCursorRange::two(
                egui::text::CCursor::new(0),
                egui::text::CCursor::new(n),
            );
            s.cursor.set_char_range(Some(range));
            s.store(ui.ctx(), id);
        }
    }
    r.lost_focus()
        .then(|| !ui.input(|i| i.key_pressed(Key::Escape)))
}

impl Tab {
    fn read(&self, p: &Path) -> Result<Vec<Entry>, String> {
        let mut v =
            fs_ops::list_dir(p, self.show_hidden).map_err(|e| format!("{}: {e}", p.display()))?;
        fs_ops::sort_grouped(&mut v, self.group, self.sort.0, self.sort.1);
        Ok(v)
    }

    fn clear_selection(&mut self) {
        self.selected.clear();
        self.anchor = None;
        self.cursor = None;
    }

    fn searching(&self) -> bool {
        !self.search.trim().is_empty()
    }

    fn cancel_search(&mut self) {
        if let Some((_, c)) = self.search_job.take() {
            c.store(true, Ordering::Relaxed);
        }
    }

    fn stop_search(&mut self) {
        self.cancel_search();
        self.search.clear();
    }

    /// (Re)starts the search from the current folder; a blank query restores the folder listing.
    fn start_search(&mut self) {
        self.cancel_search();
        let dir = self.history.current().dir().map(Path::to_path_buf);
        let (Some(dir), true) = (dir, self.searching()) else {
            self.search.clear(); // blank query, or This PC (no search there)
            self.refresh();
            return;
        };
        let q = self.search.trim().to_string();
        self.search_job = Some(fs_ops::search::spawn(dir, q, self.show_hidden));
        self.entries.clear();
        self.type_prefix.clear();
        self.clear_selection();
        self.rename = None;
        self.status.clear();
        self.view = View::Details;
    }

    /// Drains streamed results without blocking; keeps repainting while the worker runs.
    /// ponytail: results arrive in walk order until a header is clicked; insert sorted if wanted.
    fn poll_search(&mut self, ctx: &egui::Context) {
        let Some((rx, _)) = &self.search_job else {
            return;
        };
        for _ in 0..5000 {
            match rx.try_recv() {
                Ok(e) => self.entries.push(e),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.search_job = None;
                    self.resort();
                    return;
                }
            }
        }
        if self.group != fs_ops::GroupBy::None {
            self.resort();
        }
        ctx.request_repaint_after(Duration::from_millis(50));
    }

    fn show(&mut self, entries: Vec<Entry>) {
        self.stop_search();
        self.status.clear();
        self.entries = entries;
        self.type_prefix.clear();
        self.clear_selection();
        self.rename = None;
        self.address = self.history.current().to_string();
        if *self.history.current() == Location::ThisPc {
            self.load_drives();
        }
    }

    /// Lists drives now; each drive's label and space load on its own thread so a slow or
    /// not-ready drive never blocks the UI or the other tiles.
    fn load_drives(&mut self) {
        let (tx, rx) = mpsc::channel();
        self.drives = win::drives();
        self.tiles = self
            .drives
            .iter()
            .map(|root| {
                let (tx, r) = (tx.clone(), root.clone());
                std::thread::spawn(move || {
                    let _ = tx.send(win::drive_info(&r));
                });
                win::Drive::new(root)
            })
            .collect();
        self.tiles_rx = Some(rx);
    }

    fn poll_drives(&mut self, ctx: &egui::Context) {
        let Some(rx) = &self.tiles_rx else { return };
        loop {
            match rx.try_recv() {
                Ok(d) => {
                    if let Some(t) = self.tiles.iter_mut().find(|t| t.root == d.root) {
                        *t = d;
                    }
                }
                Err(TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(50));
                    return;
                }
                Err(TryRecvError::Disconnected) => {
                    self.tiles_rx = None;
                    return;
                }
            }
        }
    }

    /// This PC drive grid. Returns the drive double-clicked.
    fn drives_ui(
        &mut self,
        ui: &mut egui::Ui,
        icons: &mut Icons,
        ds: &mut DropState,
        act: &mut Option<Act>,
    ) -> Option<PathBuf> {
        let mut open = None;
        egui::ScrollArea::vertical()
            .id_salt(("pc", self.id))
            .auto_shrink(false)
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    for d in &self.tiles {
                        let (rect, r) =
                            ui.allocate_exact_size(egui::vec2(260.0, 64.0), egui::Sense::click());
                        let v = ui.visuals();
                        let p = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
                        let surface = if r.hovered() {
                            v.widgets.hovered.weak_bg_fill
                        } else {
                            v.panel_fill
                        };
                        p.rect_filled(rect, 4.0, surface);
                        p.rect_stroke(
                            rect,
                            4.0,
                            if r.has_focus() {
                                v.selection.stroke
                            } else {
                                v.widgets.noninteractive.bg_stroke
                            },
                            egui::StrokeKind::Inside,
                        );
                        let slot = egui::Rect::from_min_size(
                            rect.min + egui::vec2(INSET, 16.0),
                            egui::Vec2::splat(32.0),
                        );
                        let key = (win::IconSource::for_file(&d.root, true), true);
                        icon(ui, icons, key, slot, "🖴", v.text_color());
                        let at = |y| egui::pos2(rect.left() + 48.0, rect.top() + y);
                        let small = egui::FontId::proportional(12.0);
                        let (top, sub) = (egui::Align2::LEFT_TOP, v.weak_text_color());
                        let title = d.title();
                        p.text(
                            at(6.0),
                            top,
                            title,
                            egui::FontId::proportional(14.0),
                            v.text_color(),
                        );
                        let mut info = d.kind.name().to_string();
                        if let Some((total, free)) = d.space {
                            let bar = egui::Rect::from_min_size(
                                at(28.0),
                                egui::vec2(rect.width() - 56.0, 10.0),
                            );
                            let used = if total > 0 {
                                (1.0 - free as f32 / total as f32).clamp(0.0, 1.0)
                            } else {
                                0.0
                            };
                            let fill = if used > 0.9 {
                                v.error_fg_color
                            } else {
                                v.selection.bg_fill
                            };
                            p.rect_filled(bar, 2.0, v.extreme_bg_color);
                            let w = bar.width() * used;
                            p.rect_filled(bar.with_max_x(bar.left() + w), 2.0, fill);
                            info = format!(
                                "{} free of {}  ·  {info}",
                                fs_ops::format_size(free),
                                fs_ops::format_size(total)
                            );
                        }
                        p.text(at(44.0), top, info, small, sub);
                        drop_target(ui, &r, &d.root, ds);
                        let root = d.root.clone();
                        r.context_menu(|ui| location_menu(ui, &root, act));
                        if r.double_clicked() {
                            open = Some(d.root.clone());
                        }
                    }
                });
            });
        open
    }

    /// Refreshes, then selects the entries at `paths`.
    fn refresh_select(&mut self, paths: &[PathBuf]) {
        self.refresh();
        self.selected = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| paths.contains(&e.path))
            .map(|(i, _)| i)
            .collect();
        self.cursor = self.selected.first().copied();
        self.anchor = self.cursor;
        self.scroll_to_cursor = true;
    }

    /// Refreshes, selects the successful results and reports every failure.
    fn finish_op(&mut self, results: Vec<Result<PathBuf, String>>) {
        let (ok, errs): (Vec<_>, Vec<_>) = results.into_iter().partition(Result::is_ok);
        self.refresh_select(&ok.into_iter().flatten().collect::<Vec<_>>());
        if !errs.is_empty() {
            self.status = errs
                .into_iter()
                .filter_map(Result::err)
                .collect::<Vec<_>>()
                .join("; ");
        }
    }

    /// The item under the cursor if selected, else the first selected one.
    fn focused(&self) -> Option<usize> {
        self.cursor
            .filter(|c| self.selected.contains(c))
            .or_else(|| self.selected.first().copied())
    }

    fn selected_paths(&self) -> Vec<PathBuf> {
        self.selected
            .iter()
            .filter_map(|&i| self.entries.get(i))
            .map(|e| e.path.clone())
            .collect()
    }

    /// Puts the selection on the system clipboard (CF_HDROP), so Explorer can paste it.
    fn set_clip(&mut self, cut: bool) {
        let paths = self.selected_paths();
        if paths.is_empty() {
            return;
        }
        self.status = match win::set_clipboard_files(&paths, cut) {
            Ok(()) => format!(
                "{} item(s) {}",
                paths.len(),
                if cut { "cut" } else { "copied" }
            ),
            Err(e) => format!("Cannot use the clipboard: {e}"),
        };
    }

    /// One job per tab; reports instead of queueing.
    fn busy(&mut self) -> bool {
        if self.job.is_some() {
            self.status = "Another operation is still running".into();
        }
        self.job.is_some()
    }

    fn start_job(&mut self, items: Vec<PathBuf>, kind: jobs::Kind) {
        if items.is_empty() || self.busy() {
            return;
        }
        let verb = kind.verb();
        let (rx, cancel) = jobs::spawn(items, kind);
        self.job = Some(Job {
            verb,
            rx,
            cancel,
            progress: jobs::Progress::default(),
        });
    }

    /// Drains job messages without blocking; on completion refreshes, reports and returns true.
    fn poll_job(&mut self, ctx: &egui::Context) -> bool {
        let Some(job) = &mut self.job else {
            return false;
        };
        let mut done = None;
        for _ in 0..10_000 {
            match job.rx.try_recv() {
                Ok(jobs::Msg::Progress(p)) => job.progress = p,
                Ok(jobs::Msg::Done(r)) => {
                    done = Some(r);
                    break;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    done = Some(vec![Err("The operation stopped unexpectedly".into())]);
                    break;
                }
            }
        }
        let Some(results) = done else {
            ctx.request_repaint_after(Duration::from_millis(50));
            return false;
        };
        let cancelled = job.cancel.load(Ordering::Relaxed);
        self.job = None;
        self.finish_op(results);
        if cancelled && self.status.is_empty() {
            self.status = "Cancelled".into();
        }
        ctx.request_repaint();
        true
    }

    /// Re-lists a folder another tab's job may have changed, keeping the selection.
    fn reload(&mut self) {
        if self.job.is_none() && !self.searching() && self.rename.is_none() {
            self.refresh_select(&self.selected_paths());
        }
    }

    /// Runs a drop through the background job, like a paste.
    fn drop_items(&mut self, items: Vec<PathBuf>, dest: PathBuf, effect: Effect) {
        let cut = match effect {
            Effect::None => return,
            Effect::Copy => false,
            Effect::Move => true,
        };
        self.start_job(items, jobs::Kind::Paste { dest, cut });
    }

    fn paste(&mut self) {
        let Some(dest) = self.history.current().dir().map(Path::to_path_buf) else {
            return; // This PC: nothing to paste into
        };
        if self.busy() {
            return;
        }
        let (items, cut) = match win::clipboard_files() {
            Ok(Some(c)) if !c.0.is_empty() => c,
            Ok(_) => return, // no files on the clipboard
            Err(e) => {
                self.status = format!("Cannot paste: {e}");
                return;
            }
        };
        self.start_job(items, jobs::Kind::Paste { dest, cut });
        if cut && self.job.is_some() {
            // A cut is pasted once, like Explorer. Sources are only removed by the job itself.
            if let Err(e) = win::clear_clipboard() {
                self.status = format!("Cannot clear the clipboard: {e}");
            }
        }
    }

    fn delete_paths(&mut self, paths: Vec<PathBuf>, permanent: bool) {
        let kind = if permanent {
            jobs::Kind::Delete
        } else {
            jobs::Kind::Recycle
        };
        self.start_job(paths, kind);
    }

    /// Progress bar, Cancel button and "Copying x — 3 of 10 items, 1.2 MB of 40 MB".
    fn job_ui(&self, ui: &mut egui::Ui) {
        let Some(job) = &self.job else { return };
        let p = &job.progress;
        let frac = if p.bytes_total > 0 {
            p.bytes_done as f32 / p.bytes_total as f32
        } else if p.items_total > 0 {
            p.items_done as f32 / p.items_total as f32
        } else {
            0.0
        };
        ui.add(
            egui::ProgressBar::new(frac)
                .desired_width(160.0)
                .show_percentage(),
        );
        if ui.button("Cancel").clicked() {
            job.cancel.store(true, Ordering::Relaxed);
        }
        let mut s = format!(
            "{} {} — {} of {} items",
            job.verb, p.current, p.items_done, p.items_total
        );
        if p.bytes_total > 0 {
            s += &format!(
                ", {} of {}",
                fs_ops::format_size(p.bytes_done),
                fs_ops::format_size(p.bytes_total)
            );
        }
        ui.label(s);
    }

    fn new_folder(&mut self) {
        let Some(dir) = self.history.current().dir() else {
            return;
        };
        match ops::new_folder(dir) {
            Ok(p) => {
                self.refresh_select(std::slice::from_ref(&p));
                self.start_rename();
            }
            Err(e) => self.status = format!("Cannot create folder: {e}"),
        }
    }

    /// F2: edit the focused item's name, pre-selecting it without the extension.
    fn start_rename(&mut self) {
        let Some(e) = self.focused().and_then(|i| self.entries.get(i)) else {
            return;
        };
        let stem = match e.name.rfind('.') {
            Some(dot) if dot > 0 && !e.is_dir => &e.name[..dot],
            _ => &e.name,
        };
        self.rename = Some(Rename {
            path: e.path.clone(),
            text: e.name.clone(),
            select: Some(stem.chars().count()),
        });
    }

    fn finish_rename(&mut self, commit: bool) {
        let Some(rn) = self.rename.take() else { return };
        if commit {
            match ops::rename(&rn.path, &rn.text) {
                Ok(p) => self.refresh_select(&[p]),
                Err(e) => self.status = e,
            }
        }
    }

    /// Explorer's right-click rule; the clicked item gets the focus.
    fn right_click(&mut self, hit: Option<usize>) {
        if !hit.is_some_and(|i| self.selected.contains(&i)) {
            self.anchor = hit;
        }
        self.selected = fs_ops::selection_on_right_click(&self.selected, hit);
        self.cursor = hit;
    }

    fn properties(&mut self, paths: &[PathBuf]) {
        if let Err(e) = win::properties(paths) {
            self.status = format!("Cannot show properties: {e}");
        }
    }

    /// Alt+Enter: the selection's properties, or the current folder's if nothing is selected.
    fn selection_properties(&mut self) {
        let mut paths = self.selected_paths();
        if paths.is_empty() {
            paths.extend(self.history.current().dir().map(Path::to_path_buf));
        }
        self.properties(&paths);
    }

    /// The native shell menu for the selection; refreshes after a command ran.
    // ponytail: some commands (e.g. Compress to ZIP) finish after returning; F5 shows their result.
    fn shell_menu(&mut self) {
        match win::shell_menu(&self.selected_paths()) {
            Ok(true) => self.refresh(),
            Ok(false) => {}
            Err(e) => self.status = format!("Cannot show more options: {e}"),
        }
    }

    fn apply(&mut self, a: Act, ctx: &egui::Context) {
        let focused = self.focused().and_then(|i| self.entries.get(i));
        let focused = focused.map(|e| (e.path.clone(), e.is_dir));
        match a {
            Act::Open => {
                if let Some((p, d)) = focused {
                    self.open(p, d);
                }
            }
            Act::OpenTab => {
                self.new_tab = focused.filter(|f| f.1).map(|f| Location::Dir(f.0));
            }
            Act::Cut => self.set_clip(true),
            Act::Copy => self.set_clip(false),
            Act::Delete => self.delete_paths(self.selected_paths(), false),
            Act::Rename => self.start_rename(),
            Act::CopyPath => {
                let paths = self.selected_paths();
                let text: Vec<_> = paths
                    .iter()
                    .map(|p| format!("\"{}\"", p.display()))
                    .collect();
                ctx.copy_text(text.join("\r\n"));
                self.status = format!("{} path(s) copied", paths.len());
            }
            Act::Properties => self.properties(&self.selected_paths()),
            Act::More => self.shell_menu(),
            Act::View(v) => {
                self.view = v;
                if v != View::Details {
                    self.group = fs_ops::GroupBy::None;
                    self.resort();
                }
            }
            Act::Sort(c) => self.set_sort(c),
            Act::Group(g) => self.set_group(g),
            Act::MoveCol(col, fwd) => self.columns.move_col(col, fwd),
            Act::ToggleCol(col, on) => self.columns.toggle_hidden(col, on),
            Act::ToggleExt(b) => self.show_ext = b,
            Act::Paste => self.paste(),
            Act::NewFolder => self.new_folder(),
            Act::Refresh => self.refresh(),
            Act::FolderProperties => {
                let dir = self.history.current().dir().map(Path::to_path_buf);
                self.properties(&Vec::from_iter(dir));
            }
            Act::DriveOpen(root) => self.navigate(Location::Dir(root)),
            Act::DriveOpenTab(root) => self.new_tab = Some(Location::Dir(root)),
            Act::DriveMore(root) => match win::shell_menu(std::slice::from_ref(&root)) {
                Ok(true) => self.load_drives(),
                Ok(false) => {}
                Err(e) => self.status = format!("Cannot show more options: {e}"),
            },
            Act::DriveProperties(root) => self.properties(std::slice::from_ref(&root)),
            Act::DriveCopyPath(root) => {
                ctx.copy_text(format!("\"{}\"", root.display()));
                self.status = "Path copied".into();
            }
        }
    }

    /// Re-lists the current dir (or re-runs the active search); on error shows it with an empty list.
    fn refresh(&mut self) {
        self.preview_cache.clear();
        if self.searching() {
            self.start_search();
            return;
        }
        match self.list(self.history.current()) {
            Ok(v) => self.show(v),
            Err(e) => {
                self.show(Vec::new());
                self.status = e;
            }
        }
    }

    /// This PC has no entries; its tiles load in `show`.
    fn list(&self, loc: &Location) -> Result<Vec<Entry>, String> {
        loc.dir().map_or(Ok(Vec::new()), |p| self.read(p))
    }

    /// Lists `p` first so a failed navigation keeps the current location and history.
    fn navigate(&mut self, p: Location) {
        match self.list(&p) {
            Ok(v) => {
                self.history.push(p);
                self.show(v);
                self.scroll_set = Some(0.0);
            }
            Err(e) => {
                self.address = self.history.current().to_string();
                self.status = e;
            }
        }
    }

    fn back(&mut self) {
        if self.history.back().is_some() {
            self.stop_search();
            self.refresh();
            self.scroll_set = Some(0.0);
        }
    }

    fn forward(&mut self) {
        if self.history.forward().is_some() {
            self.stop_search();
            self.refresh();
            self.scroll_set = Some(0.0);
        }
    }

    fn up(&mut self) {
        if let Some(parent) = self.history.current().parent() {
            self.navigate(parent);
        }
    }

    fn launch(&mut self, p: &Path) {
        if let Err(e) = std::process::Command::new("explorer.exe").arg(p).spawn() {
            self.status = format!("Cannot open {}: {e}", p.display());
        }
    }

    fn open(&mut self, p: PathBuf, is_dir: bool) {
        if is_dir {
            self.navigate(Location::Dir(p));
        } else {
            self.launch(&p);
        }
    }

    fn submit_address(&mut self) {
        let mut t = self.address.trim().trim_matches('"').to_string();
        if t.len() == 2 && t.ends_with(':') {
            t.push('\\'); // "C:" alone means the drive's cwd; Explorer treats it as the root.
        }
        if t.eq_ignore_ascii_case("This PC") {
            return self.navigate(Location::ThisPc);
        }
        let p = PathBuf::from(t);
        if p.is_file() {
            self.launch(&p);
            self.address = self.history.current().to_string();
        } else {
            self.navigate(Location::Dir(p));
        }
    }

    /// Clicking a header sorts by it; clicking the active one flips direction.
    fn set_sort(&mut self, col: SortColumn) {
        self.sort = if self.sort.0 == col {
            (col, !self.sort.1)
        } else {
            (col, true)
        };
        self.resort();
    }

    fn set_group(&mut self, group: fs_ops::GroupBy) {
        self.group = group;
        if group != fs_ops::GroupBy::None {
            self.view = View::Details;
        }
        self.resort();
    }

    fn resort(&mut self) {
        let paths = self.selected_paths();
        let cursor = self
            .cursor
            .and_then(|i| self.entries.get(i))
            .map(|e| e.path.clone());
        fs_ops::sort_grouped(&mut self.entries, self.group, self.sort.0, self.sort.1);
        self.selected = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| paths.contains(&e.path))
            .map(|(i, _)| i)
            .collect();
        self.cursor = cursor.and_then(|p| self.entries.iter().position(|e| e.path == p));
        self.anchor = self.cursor;
    }

    /// Explorer click semantics: plain = single, Ctrl = toggle, Shift = range from anchor.
    fn click(&mut self, i: usize, m: Modifiers) {
        if m.shift {
            let a = self.anchor.unwrap_or(i);
            if !m.command {
                self.selected.clear();
            }
            self.selected.extend(fs_ops::range_select(a, i));
            self.anchor = Some(a);
        } else if m.command {
            if !self.selected.remove(&i) {
                self.selected.insert(i);
            }
            self.anchor = Some(i);
        } else {
            self.selected.clear();
            self.selected.insert(i);
            self.anchor = Some(i);
        }
        self.cursor = Some(i);
    }

    fn move_cursor(&mut self, delta: isize, shift: bool) {
        let Some(last) = self.entries.len().checked_sub(1) else {
            return;
        };
        let i = match self.cursor {
            Some(c) => c.saturating_add_signed(delta).min(last),
            None => 0,
        };
        self.click(
            i,
            Modifiers {
                shift,
                ..Default::default()
            },
        );
        self.scroll_to_cursor = true;
    }

    fn handle_keys(&mut self, ctx: &egui::Context) {
        if self.confirm_delete.is_some() {
            return;
        }
        if ctx.input_mut(|i| {
            i.consume_key(Modifiers::COMMAND, Key::F) || i.consume_key(Modifiers::COMMAND, Key::E)
        }) {
            self.focus_search = true;
        }
        if self.rename.is_none() && self.searching() && ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.stop_search();
            self.refresh();
        }
        let typing = ctx.text_edit_focused();
        // Alt+Enter first: a plain Enter pattern also matches with Alt held.
        let (back, fwd, up, f5, bksp, props, enter, prev) = ctx.input_mut(|i| {
            (
                i.consume_key(Modifiers::ALT, Key::ArrowLeft),
                i.consume_key(Modifiers::ALT, Key::ArrowRight),
                i.consume_key(Modifiers::ALT, Key::ArrowUp),
                i.consume_key(Modifiers::NONE, Key::F5),
                !typing && i.consume_key(Modifiers::NONE, Key::Backspace),
                !typing && i.consume_key(Modifiers::ALT, Key::Enter),
                !typing && i.consume_key(Modifiers::NONE, Key::Enter),
                !typing && i.consume_key(Modifiers::COMMAND, Key::P),
            )
        });
        if props {
            self.selection_properties();
        }
        if prev {
            self.preview = !self.preview;
        }
        if back || bksp {
            self.back();
        }
        if fwd {
            self.forward();
        }
        if up {
            self.up();
        }
        if f5 {
            self.refresh();
        }
        if enter {
            if let Some(e) = self.focused().and_then(|i| self.entries.get(i)) {
                let (p, d) = (e.path.clone(), e.is_dir);
                self.open(p, d);
            }
        }
        if typing {
            return;
        }
        if self.rename.is_none() && self.history.current().dir().is_some() {
            let letters = ctx.input(|i| {
                if i.modifiers.ctrl || i.modifiers.alt {
                    return String::new();
                }
                i.events
                    .iter()
                    .filter_map(|e| match e {
                        egui::Event::Text(s) => Some(s.as_str()),
                        _ => None,
                    })
                    .collect::<String>()
            });
            if !letters.is_empty() && !letters.chars().any(char::is_control) {
                let now = std::time::Instant::now();
                if self
                    .type_at
                    .is_none_or(|t| now.duration_since(t) > Duration::from_secs(1))
                {
                    self.type_prefix.clear();
                }
                self.type_at = Some(now);
                let next = format!("{}{letters}", self.type_prefix);
                let match_index = fs_ops::find_prefix(&self.entries, &next, self.cursor)
                    .or_else(|| fs_ops::find_prefix(&self.entries, &letters, self.cursor));
                if let Some(i) = match_index {
                    self.type_prefix = if self.entries[i]
                        .name
                        .to_lowercase()
                        .starts_with(&next.to_lowercase())
                    {
                        next
                    } else {
                        letters
                    };
                    self.click(i, Modifiers::NONE);
                    self.scroll_to_cursor = true;
                }
            }
        }
        let (all, k_up, k_down, k_left, k_right, shift) = ctx.input_mut(|i| {
            (
                i.consume_key(Modifiers::COMMAND, Key::A),
                i.key_pressed(Key::ArrowUp),
                i.key_pressed(Key::ArrowDown),
                i.key_pressed(Key::ArrowLeft),
                i.key_pressed(Key::ArrowRight),
                i.modifiers.shift,
            )
        });
        if all {
            self.selected = (0..self.entries.len()).collect();
        }
        // Clipboard shortcuts arrive as plain keys (see App::raw_input_hook).
        let (copy, cut, paste) = ctx.input_mut(|i| {
            (
                i.consume_key(Modifiers::COMMAND, Key::C),
                i.consume_key(Modifiers::COMMAND, Key::X),
                i.consume_key(Modifiers::COMMAND, Key::V),
            )
        });
        // Shift+Delete first: a plain Delete pattern also matches with Shift held.
        let (perm_del, del, f2, new_dir, more) = ctx.input_mut(|i| {
            (
                i.consume_key(Modifiers::SHIFT, Key::Delete),
                i.consume_key(Modifiers::NONE, Key::Delete),
                i.consume_key(Modifiers::NONE, Key::F2),
                i.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, Key::N),
                i.consume_key(Modifiers::SHIFT, Key::F10),
            )
        });
        if more && !self.selected.is_empty() {
            self.shell_menu();
        }
        if copy || cut {
            self.set_clip(cut);
        }
        if paste {
            self.paste();
        }
        if del {
            self.delete_paths(self.selected_paths(), false);
        }
        if perm_del && !self.selected.is_empty() {
            self.confirm_delete = Some(self.selected_paths());
        }
        if f2 {
            self.start_rename();
        }
        if new_dir {
            self.new_folder();
        }
        let row = if self.view == View::Icons {
            self.icon_cols.max(1) as isize
        } else {
            1
        };
        let horiz = if self.view == View::Icons { 1 } else { 0 };
        for (pressed, delta) in [
            (k_up, -row),
            (k_down, row),
            (k_left, -horiz),
            (k_right, horiz),
        ] {
            if pressed && delta != 0 {
                self.move_cursor(delta, shift);
            }
        }
    }

    fn status_text(&self) -> String {
        let n = match self.history.current() {
            Location::ThisPc => self.tiles.len(),
            Location::Dir(_) => self.entries.len(),
        };
        let mut s = format!("{n} items");
        if !self.selected.is_empty() {
            let total: u64 = self
                .selected
                .iter()
                .filter_map(|&i| self.entries.get(i))
                .map(|e| e.size)
                .sum();
            s += &format!(
                "    {} selected    {}",
                self.selected.len(),
                fs_ops::format_size(total)
            );
        }
        if self.search_job.is_some() {
            s += "    Searching…";
        }
        s
    }
}

const INSET: f32 = 8.0;
const NAV_HEIGHT: f32 = 26.0;

fn location_label(
    ui: &mut egui::Ui,
    current: bool,
    label: String,
    key: win::IconKey,
    icons: &mut Icons,
    glyph: &str,
) -> egui::Response {
    let (rect, r) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), NAV_HEIGHT),
        egui::Sense::click(),
    );
    let v = ui.visuals();
    let bg = if current {
        v.selection.bg_fill
    } else if r.hovered() {
        v.widgets.hovered.weak_bg_fill
    } else {
        egui::Color32::TRANSPARENT
    };
    ui.painter().rect_filled(rect, 4.0, bg);
    if current || r.has_focus() {
        ui.painter().rect_stroke(
            rect,
            4.0,
            if current {
                v.selection.stroke
            } else {
                v.widgets.hovered.bg_stroke
            },
            egui::StrokeKind::Inside,
        );
    }
    let slot = egui::Rect::from_center_size(
        egui::pos2(rect.left() + INSET + 8.0, rect.center().y),
        egui::Vec2::splat(16.0),
    );
    let fg = if current {
        v.selection.stroke.color
    } else {
        v.text_color()
    };
    icon(ui, icons, key, slot, glyph, fg);
    cell(
        ui,
        rect.with_min_x(rect.left() + INSET + 20.0),
        label,
        fg,
        false,
    );
    r
}

/// Right-hand preview pane: image, text or details for the focused/selected item.
fn preview_pane(tab: &mut Tab, ui: &mut egui::Ui, icons: &mut Icons) {
    egui::Panel::right("preview")
        .resizable(true)
        .default_size(280.0)
        .show(ui, |ui| {
            preview::show(tab, ui, icons);
        });
}

impl Tab {
    fn ui(
        &mut self,
        ui: &mut egui::Ui,
        icons: &mut Icons,
        thumbs: &mut preview::Thumbs,
        ds: &mut DropState,
    ) {
        preview::poll(self, ui.ctx());
        self.poll_search(ui.ctx());
        self.poll_drives(ui.ctx());
        let in_dir = self.history.current().dir().is_some();
        self.handle_keys(&ui.ctx().clone());

        egui::Panel::top("toolbar").show(ui, |ui| {
            ui.spacing_mut().interact_size.y = NAV_HEIGHT;
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(self.history.can_back(), egui::Button::new("⬅"))
                    .on_hover_text("Back (Alt+Left)")
                    .clicked()
                {
                    self.back();
                }
                if ui
                    .add_enabled(self.history.can_forward(), egui::Button::new("➡"))
                    .on_hover_text("Forward (Alt+Right)")
                    .clicked()
                {
                    self.forward();
                }
                let has_parent = self.history.current().parent().is_some();
                if ui
                    .add_enabled(has_parent, egui::Button::new("⬆"))
                    .on_hover_text("Up (Alt+Up)")
                    .clicked()
                {
                    self.up();
                }
                if ui.button("🔄").on_hover_text("Refresh (F5)").clicked() {
                    self.refresh();
                }
                // Keep shaped display text out of TextEdit: on the first click it gains
                // focus mid-frame and would otherwise copy presentation forms into the path.
                let id = ui.scope_id().with("address");
                if ui.memory(|m| m.has_focus(id)) {
                    let r = ui.add(
                        egui::TextEdit::singleline(&mut self.address)
                            .id(id)
                            .align(egui::Align2::LEFT_CENTER)
                            .min_size(egui::vec2(0.0, NAV_HEIGHT))
                            .desired_width(f32::INFINITY),
                    );
                    if r.lost_focus() {
                        if ui.input(|i| i.key_pressed(Key::Enter)) {
                            self.submit_address();
                        } else {
                            self.address = self.history.current().to_string();
                        }
                    }
                } else {
                    let shown = fs_ops::display_path(Path::new(&self.address));
                    let r = ui.add_sized(
                        egui::vec2(ui.available_width(), NAV_HEIGHT),
                        egui::Button::new(shown).frame(true).truncate(),
                    );
                    if r.clicked() {
                        ui.memory_mut(|m| m.request_focus(id));
                    }
                }
            });
            ui.horizontal_wrapped(|ui| {
                ui.weak("View:");
                ui.selectable_value(&mut self.view, View::Details, "☰ Details");
                ui.selectable_value(&mut self.view, View::List, "≡ List");
                ui.selectable_value(&mut self.view, View::Icons, "▦ Large icons");
                if self.view != View::Details && self.group != fs_ops::GroupBy::None {
                    self.group = fs_ops::GroupBy::None;
                    self.resort();
                }
                ui.separator();
                if ui.checkbox(&mut self.show_ext, "Extensions").changed() {
                    // show_ext read by views below from self; no refresh needed
                }
                ui.label("Calendar:");
                ui.selectable_value(&mut self.calendar, fs_ops::Calendar::Gregorian, "Gregorian");
                ui.selectable_value(&mut self.calendar, fs_ops::Calendar::Hijri, "Hijri");
                if ui.checkbox(&mut self.preview, "Preview (Ctrl+P)").changed() {
                    // preview pane toggled by the flag below; no refresh needed
                }
                if ui.checkbox(&mut self.show_hidden, "Hidden items").changed() {
                    self.refresh();
                }
                ui.separator();
                let r = ui.add_enabled(
                    in_dir,
                    egui::TextEdit::singleline(&mut self.search)
                        .hint_text("🔍 Search (Ctrl+F)")
                        .align(egui::Align2::LEFT_CENTER)
                        .min_size(egui::vec2(0.0, NAV_HEIGHT))
                        .desired_width(ui.available_width().clamp(128.0, 240.0)),
                );
                if std::mem::take(&mut self.focus_search) {
                    r.request_focus();
                }
                if r.changed() {
                    self.start_search();
                }
            });
        });

        egui::Panel::bottom("status").show(ui, |ui| {
            if self.job.is_some() {
                ui.horizontal_wrapped(|ui| self.job_ui(ui));
            }
            ui.small(self.status_text());
            if !self.status.is_empty() {
                egui::ScrollArea::vertical()
                    .id_salt("status_messages")
                    .max_height(90.0)
                    .show(ui, |ui| {
                        ui.label(egui::RichText::new(&self.status).strong());
                    });
            }
        });

        let mut go: Option<Location> = None;
        let mut act: Option<Act> = None;
        egui::Panel::left("sidebar")
            .resizable(true)
            .default_size(180.0)
            .show(ui, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    let cur = self.history.current();
                    ui.spacing_mut().interact_size.y = NAV_HEIGHT;
                    ui.label(egui::RichText::new("Quick access").small().weak());
                    for (name, p) in &self.quick {
                        let key = (win::IconSource::Path(p.clone()), false);
                        let r = location_label(
                            ui,
                            cur.dir() == Some(p),
                            name.to_string(),
                            key,
                            icons,
                            "🗀",
                        );
                        drop_target(ui, &r, p, ds);
                        let root = p.clone();
                        r.context_menu(|ui| location_menu(ui, &root, &mut act));
                        if r.clicked() {
                            go = Some(Location::Dir(p.clone()));
                        }
                    }
                    ui.separator();
                    let pc_key = (
                        win::IconSource::Path(PathBuf::from(
                            "::{20D04FE0-3AEA-1069-A2D7-08002B30309D}",
                        )),
                        false,
                    );
                    let pc = location_label(
                        ui,
                        *cur == Location::ThisPc,
                        "This PC".into(),
                        pc_key,
                        icons,
                        "💻",
                    );
                    if pc.clicked() {
                        go = Some(Location::ThisPc);
                    }
                    for d in &self.drives {
                        let label = d.display().to_string().trim_end_matches('\\').to_string();
                        let key = (win::IconSource::for_file(d, true), false);
                        let r = location_label(ui, cur.dir() == Some(d), label, key, icons, "🖴");
                        drop_target(ui, &r, d, ds);
                        let root = d.clone();
                        r.context_menu(|ui| location_menu(ui, &root, &mut act));
                        if r.clicked() {
                            go = Some(Location::Dir(d.clone()));
                        }
                    }
                });
            });

        let mut ev: Option<(usize, bool)> = None;
        if self.preview && in_dir {
            preview_pane(self, ui, icons);
        }
        let mut rename_done: Option<bool> = None;
        let mut sort_by: Option<SortColumn> = None;
        let mut col_move: Option<(SortColumn, SortColumn)> = None;
        let mut col_resize: Option<(SortColumn, f32)> = None;
        let mut col_reset: Option<SortColumn> = None;
        let mut right: Option<Option<usize>> = None;
        let mut drag: Option<usize> = None;
        let scroll = std::mem::take(&mut self.scroll_to_cursor);
        let in_search = self.searching();
        egui::CentralPanel::default()
            .frame(egui::Frame::central_panel(ui.style()).fill(ui.visuals().extreme_bg_color))
            .show(ui, |ui| {
                if !in_dir {
                    go = self
                        .drives_ui(ui, icons, ds, &mut act)
                        .map(Location::Dir)
                        .or(go.take());
                    return;
                }
                let gap = ui.spacing().item_spacing;
                let (row_h, per_row) = match self.view {
                    View::Icons => (ICON.y, self.icon_cols.max(1)),
                    _ => (ROW_H, 1),
                };
                if let Some(c) = self.cursor.filter(|_| scroll) {
                    let y = fs_ops::scroll_into_view(
                        self.scroll_y,
                        self.view_h,
                        row_h + gap.y,
                        if self.view == View::Details && self.group != fs_ops::GroupBy::None {
                            fs_ops::grouped_rows(&self.entries, self.group)
                                .iter()
                                .position(|(idx, _)| *idx == Some(c))
                                .unwrap_or(c)
                        } else {
                            c / per_row
                        },
                    );
                    self.scroll_set = Some(y);
                }
                // Salted per tab so every tab keeps its own scroll position.
                let mut area = egui::ScrollArea::vertical()
                    .id_salt(("files", self.id))
                    .auto_shrink(false);
                if let Some(y) = self.scroll_set.take() {
                    area = area.vertical_scroll_offset(y);
                }
                let n = self.entries.len();
                let rows = if self.group == fs_ops::GroupBy::None {
                    Vec::new()
                } else {
                    fs_ops::grouped_rows(&self.entries, self.group)
                };
                let width = if self.view_w > 0.0 {
                    self.view_w
                } else {
                    ui.available_width()
                };
                let cols = columns(width, in_search, &self.columns);
                if self.view == View::Details {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        for &(col, label, w) in &cols {
                            let size = egui::vec2(w, ROW_H);
                            let Some(col) = col else {
                                ui.add_sized(
                                    size,
                                    egui::Label::new(egui::RichText::new(label).strong()),
                                );
                                continue;
                            };
                            let arrow = match self.sort {
                                (c, true) if c == col => " ⬆",
                                (c, false) if c == col => " ⬇",
                                _ => "",
                            };
                            let r = ui.add_sized(
                                size,
                                egui::Button::new(format!("{label}{arrow}"))
                                    .sense(egui::Sense::click_and_drag()),
                            );
                            if r.clicked() {
                                sort_by = Some(col);
                            }
                            // Drag-rearrange: Name pinned first; Folder column has no key.
                            if col != SortColumn::Name {
                                if r.drag_started() {
                                    egui::DragAndDrop::set_payload(ui.ctx(), ColDrag(col));
                                }
                                if let Some(src) = r.dnd_hover_payload::<ColDrag>() {
                                    let src = src.0;
                                    if src != col {
                                        ui.painter().rect_stroke(
                                            r.rect,
                                            2.0,
                                            egui::Stroke::new(2.0, ui.visuals().selection.bg_fill),
                                            egui::StrokeKind::Inside,
                                        );
                                        ui.ctx().set_cursor_icon(egui::CursorIcon::Move);
                                        if r.dnd_release_payload::<ColDrag>().is_some() {
                                            col_move = Some((src, col));
                                        }
                                    }
                                }
                            }
                            // Resize: drag the right edge; double-click resets.
                            let edge = egui::Rect::from_min_size(
                                egui::pos2(r.rect.right() - 3.0, r.rect.top()),
                                egui::vec2(6.0, r.rect.height()),
                            );
                            let er = ui.interact(
                                edge,
                                ui.scope_id().with(("col_edge", col as u8)),
                                egui::Sense::click_and_drag(),
                            );
                            if er.hovered() {
                                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                            }
                            if er.dragged() {
                                // Width already includes earlier frames; use this frame's delta.
                                col_resize = Some((col, w + ui.input(|i| i.pointer.delta().x)));
                            }
                            if er.double_clicked() {
                                col_reset = Some(col);
                            }
                            r.on_hover_text(format!(
                                "{label} \u{2014} click to sort, drag to move, drag edge to resize"
                            ));
                        }
                    });
                }
                if n == 0 {
                    ui.weak(if self.search_job.is_some() {
                        "Searching…"
                    } else if in_search {
                        "No matching items"
                    } else {
                        "No visible items"
                    });
                }
                // Behind the items, so it only gets clicks on empty space.
                let bg = ui.interact(
                    ui.available_rect_before_wrap(),
                    ui.scope_id().with(("background", self.id)),
                    egui::Sense::click(),
                );
                let out = match self.view {
                    View::Details => area.show_rows(
                        ui,
                        ROW_H,
                        if rows.is_empty() { n } else { rows.len() },
                        |ui, range| {
                            for row_index in range {
                                let i = if rows.is_empty() {
                                    row_index
                                } else if let Some(i) = rows[row_index].0 {
                                    i
                                } else {
                                    let (rect, _, _) = row(ui, false, false);
                                    cell(
                                        ui,
                                        rect,
                                        rows[row_index].1.clone(),
                                        ui.visuals().strong_text_color(),
                                        false,
                                    );
                                    continue;
                                };
                                let e = &self.entries[i];
                                let (rect, r, fg) = row(ui, self.selected.contains(&i), i % 2 == 1);
                                let mut x = rect.left();
                                for &(col, _, w) in &cols {
                                    let c = egui::Rect::from_min_size(
                                        egui::pos2(x, rect.top()),
                                        egui::vec2(w, ROW_H),
                                    );
                                    x += w;
                                    match col {
                                        Some(SortColumn::Name) => {
                                            match self
                                                .rename
                                                .as_mut()
                                                .filter(|rn| rn.path == e.path)
                                            {
                                                Some(rn) => {
                                                    rename_done =
                                                        rename_box(ui, rn, Some(c)).or(rename_done);
                                                }
                                                None => {
                                                    name_cell(ui, icons, c, e, fg, self.show_ext)
                                                }
                                            }
                                        }
                                        None => {
                                            let folder =
                                                e.path.parent().map(|p| p.display().to_string());
                                            cell(ui, c, folder.unwrap_or_default(), fg, false);
                                        }
                                        Some(SortColumn::Modified) => {
                                            let t = e.modified.map(|t| {
                                                fs_ops::format_time(
                                                    t,
                                                    crate::win::local_offset(t),
                                                    self.calendar,
                                                )
                                            });
                                            cell(ui, c, t.unwrap_or_default(), fg, false);
                                        }
                                        Some(SortColumn::Type) => {
                                            cell(ui, c, e.type_name(), fg, false)
                                        }
                                        Some(SortColumn::Extension) => cell(
                                            ui,
                                            c,
                                            fs_ops::extension_of(&e.name, e.is_dir),
                                            fg,
                                            false,
                                        ),
                                        Some(SortColumn::Size) if !e.is_dir => {
                                            cell(ui, c, fs_ops::format_size(e.size), fg, true)
                                        }
                                        Some(SortColumn::Size) => {}
                                    }
                                }
                                hit(&r, i, &mut ev);
                                dnd_item(ui, &r, i, e, &mut drag, ds);
                                item_context(&r, i, e.is_dir, &mut right, &mut act);
                            }
                        },
                    ),
                    // ponytail: single column, not Explorer's column-wrapped list; wrap if users want it.
                    View::List => area.show_rows(ui, ROW_H, n, |ui, range| {
                        for i in range {
                            let e = &self.entries[i];
                            let (rect, r, fg) = row(ui, self.selected.contains(&i), i % 2 == 1);
                            match self.rename.as_mut().filter(|rn| rn.path == e.path) {
                                Some(rn) => {
                                    let edit = rect.with_max_x(rect.left() + 240.0);
                                    rename_done = rename_box(ui, rn, Some(edit)).or(rename_done);
                                }
                                None => name_cell(ui, icons, rect, e, fg, self.show_ext),
                            }
                            hit(&r, i, &mut ev);
                            dnd_item(ui, &r, i, e, &mut drag, ds);
                            item_context(&r, i, e.is_dir, &mut right, &mut act);
                        }
                    }),
                    View::Icons => area.show_viewport(ui, |ui, vp| {
                        let cols = ((ui.available_width() + gap.x) / (ICON.x + gap.x))
                            .floor()
                            .max(1.0) as usize;
                        self.icon_cols = cols;
                        let pitch = ICON.y + gap.y;
                        let rows = n.div_ceil(cols);
                        let origin = ui.max_rect().min;
                        ui.set_min_height((rows as f32 * pitch - gap.y).max(0.0));
                        let range = fs_ops::visible_range(vp.min.y, vp.height(), pitch, rows);
                        for i in range.start * cols..(range.end * cols).min(n) {
                            let e = &self.entries[i];
                            let pos = egui::vec2(
                                (i % cols) as f32 * (ICON.x + gap.x),
                                (i / cols) as f32 * pitch,
                            );
                            let rect = egui::Rect::from_min_size(origin + pos, ICON);
                            let r = ui.interact(
                                rect,
                                ui.scope_id().with(("icon", i)),
                                egui::Sense::click_and_drag(),
                            );
                            let v = ui.visuals();
                            if self.selected.contains(&i) {
                                ui.painter().rect_filled(rect, 4.0, v.selection.bg_fill);
                            } else if r.hovered() {
                                ui.painter()
                                    .rect_filled(rect, 4.0, v.widgets.hovered.weak_bg_fill);
                            }
                            let selected = self.selected.contains(&i);
                            if selected || r.has_focus() {
                                ui.painter().rect_stroke(
                                    rect,
                                    4.0,
                                    if selected {
                                        v.selection.stroke
                                    } else {
                                        v.widgets.hovered.bg_stroke
                                    },
                                    egui::StrokeKind::Inside,
                                );
                            }
                            let color = if selected {
                                v.selection.stroke.color
                            } else {
                                v.text_color()
                            };
                            let full = fs_ops::display_name(&e.name, e.is_dir, self.show_ext);
                            let name = fs_ops::visual_order(&full);
                            let name = if name.chars().count() > 14 {
                                name.chars().take(13).collect::<String>() + "…"
                            } else {
                                name
                            };
                            let top = rect.center_top();
                            let name_pos = top + egui::vec2(0.0, 66.0);
                            let slot = egui::Rect::from_center_size(
                                top + egui::vec2(0.0, 30.0),
                                egui::Vec2::new(ICON.x - 8.0, 56.0),
                            );
                            thumb_or_icon(ui, thumbs, icons, e, slot, color);
                            match self.rename.as_mut().filter(|rn| rn.path == e.path) {
                                Some(rn) => {
                                    let edit = egui::Rect::from_center_size(
                                        name_pos,
                                        egui::vec2(ICON.x - INSET, 20.0),
                                    );
                                    rename_done = rename_box(ui, rn, Some(edit)).or(rename_done);
                                }
                                None => {
                                    ui.painter()
                                        .with_clip_rect(
                                            rect.shrink(INSET).intersect(ui.clip_rect()),
                                        )
                                        .text(
                                            name_pos,
                                            egui::Align2::CENTER_CENTER,
                                            name,
                                            egui::FontId::proportional(12.0),
                                            color,
                                        );
                                }
                            }
                            let r = r.on_hover_text(&e.name);
                            hit(&r, i, &mut ev);
                            dnd_item(ui, &r, i, e, &mut drag, ds);
                            item_context(&r, i, e.is_dir, &mut right, &mut act);
                        }
                    }),
                };
                if bg.secondary_clicked() {
                    right = Some(None);
                }
                let (view, sort, group, layout, se) = (
                    self.view,
                    self.sort.0,
                    self.group,
                    self.columns.clone(),
                    self.show_ext,
                );
                bg.context_menu(|ui| folder_menu(ui, view, sort, group, &layout, se, &mut act));
                self.scroll_y = out.state.clamped_offset().y;
                self.view_h = out.inner_rect.height();
                self.view_w = out.inner_rect.width();
            });

        if let Some(commit) = rename_done {
            self.finish_rename(commit);
            ev = None; // the click that ended the rename may point at a stale index
            right = None;
        }
        if let Some(hit) = right {
            self.right_click(hit);
        }
        if let Some(i) = drag {
            // Like Explorer: dragging an unselected item drags only it.
            if !self.selected.contains(&i) {
                self.click(i, Modifiers::NONE);
            }
            egui::DragAndDrop::set_payload(ui.ctx(), Drag(self.selected_paths()));
        }
        if let Some(col) = sort_by {
            self.set_sort(col);
        }
        if let Some((src, dst)) = col_move {
            self.columns.move_col_to(src, dst);
        }
        if let Some((col, w)) = col_resize {
            self.columns.set_width(col, w);
        }
        if let Some(col) = col_reset {
            self.columns.clear_width(col);
        }
        if let Some((i, dbl)) = ev {
            if dbl {
                if let Some(e) = self.entries.get(i) {
                    let (p, d) = (e.path.clone(), e.is_dir);
                    self.open(p, d);
                }
            } else {
                let m = ui.input(|i| i.modifiers);
                self.click(i, m);
            }
        }
        if let Some(a) = act {
            self.apply(a, ui.ctx());
        }
        if let Some(p) = go {
            self.navigate(p);
        }

        if let Some(paths) = &self.confirm_delete {
            let msg = match paths.as_slice() {
                [p] => format!(
                    "Permanently delete '{}'?",
                    p.file_name().unwrap_or(p.as_os_str()).to_string_lossy()
                ),
                v => format!("Permanently delete these {} items?", v.len()),
            };
            let mut answer = None;
            let m = egui::Modal::new(egui::Id::unique("confirm_delete")).show(ui.ctx(), |ui| {
                ui.heading("Delete permanently");
                ui.label(msg);
                ui.label("This cannot be undone.");
                ui.horizontal(|ui| {
                    if ui.button("Delete").clicked() {
                        answer = Some(true);
                    }
                    if ui.button("Cancel").clicked() {
                        answer = Some(false);
                    }
                });
            });
            if m.should_close() {
                answer.get_or_insert(false);
            }
            if let Some(yes) = answer {
                let paths = self.confirm_delete.take().unwrap_or_default();
                if yes {
                    self.delete_paths(paths, true);
                }
            }
        }
    }
}

/// Tab label: the folder name, "C:" for a drive root, or "This PC".
fn tab_title(loc: &Location) -> String {
    let Some(p) = loc.dir() else {
        return loc.to_string();
    };
    match p.file_name() {
        Some(n) => fs_ops::visual_order(&n.to_string_lossy()),
        None => fs_ops::display_path(p).trim_end_matches('\\').to_string(),
    }
}

/// Active index after closing tab `closed` out of `len` (> 1) tabs.
fn active_after_close(active: usize, closed: usize, len: usize) -> usize {
    if closed < active || active == len - 1 {
        active - 1
    } else {
        active
    }
}

pub struct App {
    tabs: Vec<Tab>,
    active: usize,
    icons: Icons,
    thumbs: preview::Thumbs,
}

impl Default for App {
    fn default() -> Self {
        Self {
            tabs: vec![Tab::new(Location::ThisPc)],
            active: 0,
            icons: Icons::default(),
            thumbs: preview::Thumbs::default(),
        }
    }
}

impl App {
    fn open_tab(&mut self, p: Location) {
        self.tabs.push(Tab::new(p));
        self.active = self.tabs.len() - 1;
    }

    /// The last tab cannot be closed.
    fn close_tab(&mut self, i: usize) {
        if self.tabs.len() > 1 && i < self.tabs.len() {
            self.active = active_after_close(self.active, i, self.tabs.len());
            let mut t = self.tabs.remove(i);
            t.cancel_search();
            if let Some(job) = &t.job {
                job.cancel.store(true, Ordering::Relaxed); // cancel cleans up; sources stay
            }
        }
    }

    /// The focused selected entry of the active tab, if it is a folder.
    fn focused_dir(&self) -> Option<PathBuf> {
        let t = &self.tabs[self.active];
        t.focused()
            .and_then(|i| t.entries.get(i))
            .filter(|e| e.is_dir)
            .map(|e| e.path.clone())
    }
}

impl eframe::App for App {
    /// egui's own clipboard shortcuts are off (main.rs) because its Ctrl+V needs text on the
    /// clipboard and never sees files. Text fields still get Copy/Cut/Paste events here;
    /// elsewhere Ctrl+C/X/V stay keys for the file view.
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        if !ctx.text_edit_focused() {
            return;
        }
        raw.events.retain_mut(|e| {
            let egui::Event::Key {
                key,
                pressed: true,
                modifiers: m,
                ..
            } = *e
            else {
                return true;
            };
            let cmd = m.command_only();
            let paste = (key == Key::V && cmd) || (key == Key::Insert && m.shift && !m.ctrl);
            *e = if (key == Key::C && cmd) || (key == Key::Insert && m.ctrl && !m.shift) {
                egui::Event::Copy
            } else if (key == Key::X && cmd) || (key == Key::Delete && m.shift && !m.ctrl) {
                egui::Event::Cut
            } else if paste {
                match win::clipboard_text() {
                    Some(t) if !t.is_empty() => egui::Event::Paste(t),
                    _ => return false,
                }
            } else {
                return true;
            };
            true
        });
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        // Every tab's job is polled so a background tab still refreshes when its job ends.
        let done: Vec<bool> = self.tabs.iter_mut().map(|t| t.poll_job(ui.ctx())).collect();
        if done.contains(&true) {
            // A job may have changed folders other tabs show (e.g. a drop onto a tab).
            for (t, _) in self.tabs.iter_mut().zip(done).filter(|(_, d)| !d) {
                t.reload();
            }
        }
        let mut ds = DropState::new(ui.ctx());
        let mut open_new: Option<Location> = None;
        let mut close: Option<usize> = None;
        // The preview pane is drawn by the active Tab; background tabs keep their own.
        // Tab keys are ignored while a modal is open so it cannot be hidden in a background tab.
        if self.tabs[self.active].confirm_delete.is_none() {
            // Ctrl+Shift+Tab first: a Ctrl+Tab pattern also matches with Shift held.
            let (new, close_key, prev, next) = ui.ctx().input_mut(|i| {
                (
                    i.consume_key(Modifiers::COMMAND, Key::T),
                    i.consume_key(Modifiers::COMMAND, Key::W),
                    i.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, Key::Tab),
                    i.consume_key(Modifiers::COMMAND, Key::Tab),
                )
            });
            let n = self.tabs.len();
            if next {
                self.active = (self.active + 1) % n;
            }
            if prev {
                self.active = (self.active + n - 1) % n;
            }
            if new {
                open_new = Some(Location::ThisPc);
            }
            if close_key {
                close = Some(self.active);
            }
        }

        let dir = self.focused_dir();
        egui::Panel::top("tabs").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().interact_size.y = NAV_HEIGHT;
                if ui.button("➕").on_hover_text("New tab (Ctrl+T)").clicked() {
                    open_new = Some(Location::ThisPc);
                }
                ui.separator();
                if ui
                    .add_enabled(dir.is_some(), egui::Button::new("Open in new tab"))
                    .clicked()
                {
                    open_new = dir.map(Location::Dir);
                }
                ui.separator();
                egui::ScrollArea::horizontal()
                    .id_salt("tab strip")
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            for (i, t) in self.tabs.iter().enumerate() {
                                let r = ui
                                    .add_sized(
                                        egui::vec2(128.0, NAV_HEIGHT),
                                        egui::Button::selectable(
                                            i == self.active,
                                            format!("🗀 {}", tab_title(t.history.current())),
                                        )
                                        .truncate(),
                                    )
                                    .on_hover_text(format!(
                                        "{}\nMiddle-click or Ctrl+W to close",
                                        t.history.current()
                                    ));
                                if i == self.active {
                                    let edge = r.rect.shrink(2.0);
                                    ui.painter().hline(
                                        edge.x_range(),
                                        edge.bottom(),
                                        ui.visuals().selection.stroke,
                                    );
                                }
                                // ponytail: no hover-to-switch while dragging; drop onto the tab instead.
                                if let Some(p) = t.history.current().dir() {
                                    drop_target(ui, &r, p, &mut ds);
                                }
                                if r.clicked() {
                                    self.active = i;
                                }
                                if r.middle_clicked() {
                                    close = Some(i);
                                }
                            }
                        });
                    });
            });
        });
        if let Some(i) = close {
            self.close_tab(i);
        }
        if let Some(p) = open_new {
            self.open_tab(p);
        }
        self.tabs[self.active].ui(ui, &mut self.icons, &mut self.thumbs, &mut ds);
        let tab = &mut self.tabs[self.active];
        if let Some((items, dest, effect)) = ds.drop.take() {
            tab.drop_items(items, dest, effect);
        } else if let Some(x) = ds.ext.take() {
            if x.dropped && !ds.over {
                // Not over a folder: Explorer drops copy into the current folder.
                if let Some(dir) = tab.history.current().dir().map(Path::to_path_buf) {
                    let effect = drop_effect(&x.files, &dir, true, false);
                    tab.drop_items(x.files, dir, effect);
                }
            } else if !x.dropped {
                ui.ctx().request_repaint_after(Duration::from_millis(30)); // follow the pointer
            }
        }
        if !ds.over && egui::DragAndDrop::has_payload_of_type::<Drag>(ui.ctx()) {
            ui.ctx().set_cursor_icon(egui::CursorIcon::NoDrop);
        }
        if let Some(p) = self.tabs[self.active].new_tab.take() {
            self.open_tab(p);
        }
        // After drawing, so this frame's new lookups keep repaints coming until they land.
        let ctx = ui.ctx().clone();
        let busy = self.icons.poll(|k, img| {
            let px = egui::ColorImage::from_rgba_unmultiplied([img.width, img.height], &img.rgba);
            ctx.load_texture(format!("icon {k:?}"), px, egui::TextureOptions::LINEAR)
        });
        let tbusy = self.thumbs.poll(&ctx);
        if busy || tbusy {
            ctx.request_repaint_after(Duration::from_millis(30));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_and_close_index() {
        let dir = |s: &str| Location::Dir(PathBuf::from(s));
        assert_eq!(tab_title(&dir("C:\\Users\\bob")), "bob");
        assert_eq!(tab_title(&dir("C:\\")), "C:");
        assert_eq!(tab_title(&Location::ThisPc), "This PC");
        assert_eq!(active_after_close(2, 0, 3), 1); // closed before active
        assert_eq!(active_after_close(0, 2, 3), 0); // closed after active
        assert_eq!(active_after_close(2, 2, 3), 1); // closed active last
        assert_eq!(active_after_close(0, 0, 2), 0); // closed active first
    }

    #[test]
    fn tabs_navigate_independently() {
        let root = std::env::temp_dir().join(format!("rwm_tabs_{}", std::process::id()));
        let sub = root.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        let mut app = App::default();
        assert_eq!(app.tabs[0].history.current(), &Location::ThisPc);
        app.tabs[0].navigate(Location::Dir(root.clone()));
        app.open_tab(Location::Dir(root.clone()));
        assert_eq!(app.active, 1);
        app.tabs[1].navigate(Location::Dir(sub.clone()));
        let at = |t: &Tab| t.history.current().dir().map(Path::to_path_buf);
        assert_eq!(at(&app.tabs[0]), Some(root.clone()));
        assert_eq!(at(&app.tabs[1]), Some(sub.clone()));
        app.tabs[1].back();
        assert_eq!(at(&app.tabs[1]), Some(root.clone()));
        app.tabs[0].back();
        assert_eq!(app.tabs[0].history.current(), &Location::ThisPc);
        app.tabs[0].paste(); // disabled on This PC: no-op, no panic
        assert!(app.tabs[0].job.is_none());
        app.close_tab(1);
        app.close_tab(0);
        assert_eq!((app.tabs.len(), app.active), (1, 0), "last tab stays");
        std::fs::remove_dir_all(&root).unwrap();
    }
}
