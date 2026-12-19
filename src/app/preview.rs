//! Right-hand preview pane: image, text, or details for the focused item.

use super::{glyph, icon, Tab};
use crate::fs_ops::{self, PreviewKind};
use eframe::egui;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::Duration;

/// Caps so a huge file can't stall the UI or blow GPU memory.
const MAX_IMG_BYTES: u64 = 32 * 1024 * 1024;
const MAX_TXT: usize = 256 * 1024;
const MAX_DIM: u32 = 2048;
/// Thumbnail caps: tiles decode once on a worker, capped like previews.
pub const THUMB_DIM: u32 = 256;
pub const MAX_THUMB_BYTES: u64 = 32 * 1024 * 1024;
const MAX_THUMBS: usize = 512;

/// Decoded pixels: (rgba, width, height).
pub type Decoded = (Vec<u8>, u32, u32);

pub struct ImageTex {
    pub tex: egui::TextureHandle,
    pub size: egui::Vec2,
}

pub struct Cache {
    pub images: HashMap<PathBuf, Option<ImageTex>>,
    pub texts: HashMap<PathBuf, String>,
    pub pending: Option<PathBuf>,
    #[allow(dead_code)] // ponytail: queued stamp kept for a future decode timeout.
    pub pending_since: std::time::Instant,
}

impl Cache {
    pub fn new() -> Self {
        Self {
            images: HashMap::new(),
            texts: HashMap::new(),
            pending: None,
            pending_since: std::time::Instant::now(),
        }
    }

    /// Drops every cached preview; called on refresh so edits/renames never show stale content.
    pub fn clear(&mut self) {
        self.images.clear();
        self.texts.clear();
        self.pending = None;
    }
}

/// Decodes an image file to RGBA, downscaled to fit `max_dim` on the long side.
fn decode(path: &std::path::Path, max_dim: u32) -> Option<Decoded> {
    if std::fs::metadata(path).map_or(true, |m| m.len() > MAX_THUMB_BYTES) {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    let img = image::load_from_memory(&bytes).ok()?;
    let img = if img.width().max(img.height()) > max_dim {
        img.thumbnail(max_dim, max_dim)
    } else {
        img
    };
    let (w, h) = (img.width(), img.height());
    Some((img.to_rgba8().into_raw(), w, h))
}

fn load_image(path: &std::path::Path) -> Option<Decoded> {
    decode(path, MAX_DIM)
}

/// Thumbnail decode for the Icons view; `None` for unreadable/oversized/corrupt files.
pub fn load_thumb(path: &std::path::Path) -> Option<Decoded> {
    decode(path, THUMB_DIM)
}

/// `src` fitted inside `slot`, aspect preserved (upscaling allowed, textures are LINEAR).
pub fn fit_size(src: egui::Vec2, slot: egui::Vec2) -> egui::Vec2 {
    if src.x <= 0.0 || src.y <= 0.0 {
        return slot;
    }
    let s = (slot.x / src.x).min(slot.y / src.y);
    src * s
}

fn load_text(path: &std::path::Path) -> String {
    match fs_ops::read_text_preview(path, MAX_TXT) {
        Ok(mut s) => {
            if s.contains('\0') {
                return "Binary file — open it to inspect.".into();
            }
            if s.len() > MAX_TXT {
                // truncate at char boundary
                let take = s
                    .char_indices()
                    .take_while(|(i, _)| *i < MAX_TXT)
                    .last()
                    .map(|(i, c)| i + c.len_utf8())
                    .unwrap_or(MAX_TXT);
                s.truncate(take);
                s.push_str("\n…");
            }
            s
        }
        Err(e) => format!("Cannot read preview: {e}"),
    }
}

/// Large shell icon with `label` beside it (space allocated, so the label can't overlap).
fn icon_row(
    tab: &Tab,
    ui: &mut egui::Ui,
    icons: &mut super::Icons,
    e: &fs_ops::Entry,
    label: String,
) {
    let _ = tab;
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(egui::Vec2::splat(48.0), egui::Sense::hover());
        let key = (crate::win::IconSource::for_file(&e.path, e.is_dir), true);
        icon(ui, icons, key, rect, glyph(e), ui.visuals().text_color());
        ui.label(label);
    });
}

pub fn show(tab: &mut Tab, ui: &mut egui::Ui, icons: &mut super::Icons) {
    let Some(idx) = tab.focused() else {
        ui.label(egui::RichText::new("No item selected").weak());
        ui.label("Select a file to preview it.");
        return;
    };
    let Some(e) = tab.entries.get(idx).cloned() else {
        return;
    };
    ui.heading(fs_ops::visual_order(&e.name));
    ui.separator();
    if e.is_dir {
        icon_row(tab, ui, icons, &e, "Folder".into());
    } else {
        match fs_ops::preview_kind(&e.name) {
            PreviewKind::Image => {
                if e.size > MAX_IMG_BYTES {
                    ui.label(format!(
                        "Image too large ({}).",
                        fs_ops::format_size(e.size)
                    ));
                } else if let Some(Some(t)) = tab.preview_cache.images.get(&e.path) {
                    // Fit width and height (footer stays visible); never upscale.
                    let scale = (ui.available_width() / t.size.x)
                        .min(((ui.available_height() - 140.0) / t.size.y).max(0.01))
                        .clamp(0.01, 1.0);
                    let rect = ui
                        .allocate_exact_size(t.size * scale, egui::Sense::hover())
                        .0;
                    ui.painter().image(
                        t.tex.id(),
                        rect,
                        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                        egui::Color32::WHITE,
                    );
                } else if tab.preview_cache.images.contains_key(&e.path) {
                    ui.label("Cannot decode this image.");
                } else if tab.preview_cache.pending.as_ref() == Some(&e.path) {
                    ui.spinner();
                    ui.label("Loading preview…");
                    ui.ctx().request_repaint_after(Duration::from_millis(30));
                } else {
                    tab.preview_cache.pending = Some(e.path.clone());
                    tab.preview_cache.pending_since = std::time::Instant::now();
                    ui.ctx().request_repaint_after(Duration::from_millis(10));
                }
            }
            PreviewKind::Text => {
                let text = tab
                    .preview_cache
                    .texts
                    .entry(e.path.clone())
                    .or_insert_with(|| load_text(&e.path));
                egui::ScrollArea::vertical()
                    .id_salt(("preview_text", e.path.clone()))
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.label(text.as_str());
                    });
            }
            PreviewKind::Other => {
                icon_row(tab, ui, icons, &e, e.type_name());
            }
        }
        ui.separator();
        ui.label(format!("Size: {}", fs_ops::format_size(e.size)));
    }
    if let Some(t) = e.modified {
        ui.label(format!(
            "Modified: {}",
            fs_ops::format_time(t, crate::win::local_offset(t), tab.calendar)
        ));
    }
    ui.label(fs_ops::display_path(&e.path));
    if ui.button("Open").clicked() {
        tab.open(e.path.clone(), e.is_dir);
    }
}

/// Finishes a queued image decode outside the draw pass. Call once per frame.
/// ponytail: decode runs on the UI thread but is capped (32 MB in, 2048 px out);
/// move to a worker thread only if big images visibly hitch.
pub fn poll(tab: &mut Tab, ctx: &egui::Context) {
    let Some(path) = tab.preview_cache.pending.take() else {
        return;
    };
    let loaded = load_image(&path).map(|(rgba, w, h)| {
        let img = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
        let tex = ctx.load_texture(
            format!("preview {}", path.display()),
            img,
            egui::TextureOptions::LINEAR,
        );
        ImageTex {
            tex,
            size: egui::vec2(w as f32, h as f32),
        }
    });
    tab.preview_cache.images.insert(path, loaded);
    ctx.request_repaint();
}

impl Default for Cache {
    fn default() -> Self {
        Self::new()
    }
}

/// Session thumbnail cache for the Icons view, shared by all tabs like shell icons.
/// Decodes run on one worker thread, so `get` never blocks the UI; visible rows only
/// are ever requested (the view is virtualized).
/// ponytail: images only. Video/PDF thumbnails need the shell extractor
/// (IThumbnailProvider via IShellItemImageFactory) — add when users ask.
/// ponytail: no mtime invalidation; a edited file keeps its tile until restart or cache-cap clear.
pub struct Thumbs {
    slots: HashMap<PathBuf, Option<ImageTex>>,
    pending: usize,
    tx: Sender<PathBuf>,
    rx: Receiver<(PathBuf, Option<Decoded>)>,
}

impl Default for Thumbs {
    fn default() -> Self {
        let (tx, req) = mpsc::channel::<PathBuf>();
        let (done, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for path in req {
                if done.send((path.clone(), load_thumb(&path))).is_err() {
                    break;
                }
            }
        });
        Self {
            slots: HashMap::new(),
            pending: 0,
            tx,
            rx,
        }
    }
}

impl Thumbs {
    /// The cached thumbnail; the first call for a path queues a decode and returns `None`.
    pub fn get(&mut self, path: &std::path::Path) -> Option<&ImageTex> {
        if !self.slots.contains_key(path) && self.slots.len() > MAX_THUMBS {
            self.slots.clear(); // crude bound on GPU memory; re-decoded on demand
        }
        match self.slots.entry(path.to_path_buf()) {
            std::collections::hash_map::Entry::Occupied(o) => o.into_mut().as_ref(),
            std::collections::hash_map::Entry::Vacant(v) => {
                if self.tx.send(v.key().clone()).is_ok() {
                    self.pending += 1;
                }
                v.insert(None);
                None
            }
        }
    }

    /// Stores finished decodes as textures. True if anything arrived or is still pending.
    pub fn poll(&mut self, ctx: &egui::Context) -> bool {
        let mut got = false;
        loop {
            match self.rx.try_recv() {
                Ok((path, loaded)) => {
                    self.pending = self.pending.saturating_sub(1);
                    let tex = loaded.map(|(rgba, w, h)| {
                        let img = egui::ColorImage::from_rgba_unmultiplied(
                            [w as usize, h as usize],
                            &rgba,
                        );
                        ImageTex {
                            tex: ctx.load_texture(
                                format!("thumb {}", path.display()),
                                img,
                                egui::TextureOptions::LINEAR,
                            ),
                            size: egui::vec2(w as f32, h as f32),
                        }
                    });
                    self.slots.insert(path, tex);
                    got = true;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.pending = 0;
                    break;
                }
            }
        }
        got || self.pending > 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_png(tag: &str, w: u32, h: u32) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rwm_thumb_{}_{}", tag, std::process::id()));
        let _ = fs::create_dir_all(&d);
        let p = d.join("img.png");
        image::DynamicImage::new_rgb8(w, h).save(&p).unwrap();
        p
    }

    #[test]
    fn load_thumb_downscales_and_preserves_aspect() {
        let p = temp_png("big", 600, 400);
        let (px, w, h) = load_thumb(&p).unwrap();
        assert_eq!(w, 256);
        assert!((170..=171).contains(&h), "{w}x{h}");
        assert_eq!(px.len(), w as usize * h as usize * 4);
        fs::remove_file(&p).unwrap();
    }

    #[test]
    fn load_thumb_small_and_bad_files() {
        let p = temp_png("small", 10, 8);
        let (_, w, h) = load_thumb(&p).unwrap();
        assert_eq!((w, h), (10, 8)); // no upscale at decode time
        let bad = p.with_file_name("bad.png");
        fs::write(&bad, b"not an image").unwrap();
        assert!(load_thumb(&bad).is_none());
        assert!(load_thumb(&p.with_file_name("missing.png")).is_none());
        fs::remove_file(&p).unwrap();
        fs::remove_file(&bad).unwrap();
    }

    #[test]
    fn fit_size_fits_inside_slot() {
        let slot = egui::vec2(88.0, 56.0);
        let wide = fit_size(egui::vec2(256.0, 128.0), slot);
        assert!(wide.x <= slot.x && wide.y <= slot.y && wide.x > 80.0);
        let tall = fit_size(egui::vec2(64.0, 256.0), slot);
        assert!(tall.y <= slot.y && tall.x < slot.x);
        assert_eq!(fit_size(egui::Vec2::ZERO, slot), slot);
    }

    #[test]
    fn thumbs_get_queues_once_then_polls() {
        let p = temp_png("queue", 40, 30);
        let ctx = egui::Context::default();
        let mut t = Thumbs::default();
        assert!(t.get(&p).is_none()); // queued, loading
        assert!(t.get(&p).is_none()); // still pending, no second queue corruption
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while t.poll(&ctx) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        let got = t.get(&p).expect("thumbnail decoded");
        assert_eq!(got.size, egui::vec2(40.0, 30.0));
        fs::remove_file(&p).unwrap();
    }
}
