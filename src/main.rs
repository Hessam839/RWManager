#![windows_subsystem = "windows"]

mod app;
#[allow(dead_code)] // ponytail: remaining helpers wired into UI in later tasks
mod fs_ops;
mod win;

use eframe::egui;

fn app_icon() -> Option<egui::IconData> {
    let bytes = include_bytes!("../assets/rwmanager.ico");
    let img = image::load_from_memory(bytes).ok()?;
    let (w, h) = (img.width(), img.height());
    Some(egui::IconData {
        rgba: img.to_rgba8().into_raw(),
        width: w,
        height: h,
    })
}

fn main() -> eframe::Result {
    win::set_app_user_model_id();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("RWManager")
            .with_inner_size([1100.0, 700.0])
            .with_icon(app_icon().unwrap_or_default()),
        // Ctrl+C/X/V are handled by App (files) and App::raw_input_hook (text fields).
        clipboard_shortcuts: false,
        ..Default::default()
    };
    eframe::run_native(
        "RWManager",
        options,
        Box::new(|cc| {
            app::theme::install(&cc.egui_ctx);
            Ok(Box::new(app::App::default()))
        }),
    )
}
