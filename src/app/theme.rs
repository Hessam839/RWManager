use eframe::egui::{
    self, Color32, FontData, FontFamily, FontInsert, FontPriority, InsertFontFamily, Stroke, Theme,
};
use std::path::PathBuf;

/// Adds system Vazir (Persian/Arabic) as highest-priority Proportional fallback. No-op without it.
/// ponytail: not bundled; copy Vazir.ttf beside the exe if RWManager must run on clean Windows.
pub(crate) fn install_vazir(ctx: &egui::Context) {
    let Ok(windir) = std::env::var("WINDIR") else {
        return;
    };
    let dir = PathBuf::from(windir).join("Fonts");
    for name in ["Vazir.ttf", "Vazir-Medium.ttf", "Vazir-Bold.ttf"] {
        let path = dir.join(name);
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        ctx.add_font(FontInsert {
            name: format!("vazir-{name}"),
            data: FontData::from_owned(bytes),
            families: vec![InsertFontFamily {
                family: FontFamily::Proportional,
                priority: FontPriority::Highest,
            }],
        });
    }
}

pub(crate) fn install(ctx: &egui::Context) {
    install_vazir(ctx);
    for theme in [Theme::Light, Theme::Dark] {
        ctx.style_mut_of(theme, |style| {
            let v = &mut style.visuals;
            let rgb = Color32::from_rgb;
            let (canvas, chrome, body, secondary, border, blue) = match theme {
                Theme::Light => (
                    rgb(242, 243, 244),
                    rgb(251, 251, 250),
                    rgb(32, 40, 49),
                    rgb(78, 89, 101),
                    rgb(192, 198, 204),
                    rgb(31, 91, 153),
                ),
                Theme::Dark => (
                    rgb(30, 34, 40),
                    rgb(41, 46, 53),
                    rgb(237, 240, 244),
                    rgb(187, 196, 207),
                    rgb(78, 86, 96),
                    rgb(48, 96, 151),
                ),
            };
            v.panel_fill = chrome;
            v.window_fill = chrome;
            v.extreme_bg_color = canvas;
            v.faint_bg_color = canvas.lerp_to_gamma(chrome, 0.45);
            v.weak_text_color = Some(secondary);
            v.selection.bg_fill = blue;
            v.selection.stroke = Stroke::new(1.0, Color32::WHITE);
            v.window_stroke = Stroke::new(1.0, border);
            let w = &mut v.widgets;
            for state in [
                &mut w.noninteractive,
                &mut w.inactive,
                &mut w.hovered,
                &mut w.active,
                &mut w.open,
            ] {
                state.fg_stroke.color = body;
                state.bg_stroke = v.window_stroke;
                state.corner_radius = 4.into();
            }
            w.inactive.weak_bg_fill = chrome;
            w.hovered.bg_stroke = Stroke::new(1.5, secondary);
            w.active.bg_stroke = Stroke::new(2.0, secondary);
            style.spacing.item_spacing = egui::vec2(8.0, 4.0);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn luminance(c: Color32) -> f64 {
        let linear = |byte: u8| {
            let s = f64::from(byte) / 255.0;
            if s <= 0.04045 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(c.r()) + 0.7152 * linear(c.g()) + 0.0722 * linear(c.b())
    }

    #[test]
    fn vazir_loaded() {
        // Persian word must have a glyph after install (system Vazir present on this machine).
        let ctx = egui::Context::default();
        install(&ctx);
        let fonts = ctx.fonts_mut(|f| f.has_glyph(&egui::FontId::proportional(14.0), 'پ'));
        if std::path::Path::new(&format!(
            "{}/Fonts/Vazir.ttf",
            std::env::var("WINDIR").unwrap_or_default()
        ))
        .exists()
        {
            assert!(fonts, "Vazir Persian glyph missing");
        }
    }

    #[test]
    fn satin_text_contrast() {
        let ctx = egui::Context::default();
        install(&ctx);
        for theme in [Theme::Light, Theme::Dark] {
            let style = ctx.style_of(theme);
            let v = &style.visuals;
            let check = |fg, bg| {
                let (a, b) = (luminance(fg), luminance(bg));
                assert!(
                    (a.max(b) + 0.05) / (a.min(b) + 0.05) >= 4.5,
                    "{theme:?}: {fg:?} on {bg:?}"
                );
            };
            for bg in [
                v.panel_fill,
                v.extreme_bg_color,
                v.faint_bg_color,
                v.widgets.hovered.weak_bg_fill,
            ] {
                check(v.text_color(), bg);
                check(v.weak_text_color(), bg);
            }
            check(v.selection.stroke.color, v.selection.bg_fill);
        }
    }
}
