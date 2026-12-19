use eframe::egui;
use std::path::PathBuf;

use crate::types::FileTheme;

/// 日本語フォント（Windows 標準フォント）を設定する。Filer / Search 共通で利用する。
pub fn setup_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();

    let mut font_loaded = false;
    for path in japanese_font_candidates() {
        if let Ok(font_data) = std::fs::read(path) {
            fonts.font_data.insert(
                "japanese_font".to_owned(),
                std::sync::Arc::new(egui::FontData::from_owned(font_data)),
            );
            fonts
                .families
                .get_mut(&egui::FontFamily::Proportional)
                .unwrap()
                .insert(0, "japanese_font".to_owned());
            fonts
                .families
                .get_mut(&egui::FontFamily::Monospace)
                .unwrap()
                .push("japanese_font".to_owned());
            font_loaded = true;
            break;
        }
    }

    if font_loaded {
        ctx.set_fonts(fonts);
    }
}

/// 日本語フォントの候補（優先順）。Windows フォルダは `C:\Windows` 固定にせず環境変数から求める。
/// 繁体字中国語フォント（msjh）は漢字の字形が日本語と異なるため、最後の手段としてのみ使う。
pub fn japanese_font_candidates() -> Vec<PathBuf> {
    let windir = std::env::var_os("WINDIR")
        .or_else(|| std::env::var_os("SystemRoot"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let fonts_dir = windir.join("Fonts");
    [
        "meiryo.ttc",
        "YuGothM.ttc",
        "YuGothR.ttc",
        "msgothic.ttc",
        "msjh.ttc",
    ]
    .iter()
    .map(|name| fonts_dir.join(name))
    .collect()
}

pub fn paint_dir_icon(ui: &mut egui::Ui, rect: egui::Rect, color: egui::Color32) {
    let painter = ui.painter();
    let r = rect.shrink(2.0);
    painter.rect_filled(r, 1.0_f32, color.gamma_multiply(0.3));
    painter.rect_stroke(
        r,
        1.0_f32,
        egui::Stroke::new(1.0_f32, color),
        egui::StrokeKind::Middle,
    );
    let tab_rect =
        egui::Rect::from_min_max(r.min, egui::pos2(r.min.x + r.width() * 0.4, r.min.y - 2.0));
    painter.rect_filled(tab_rect, 1.0_f32, color);
}

pub fn paint_file_icon(ui: &mut egui::Ui, rect: egui::Rect, color: egui::Color32) {
    let painter = ui.painter();
    let r = rect.shrink(3.0);
    painter.rect_stroke(
        r,
        1.0_f32,
        egui::Stroke::new(1.0_f32, color),
        egui::StrokeKind::Middle,
    );
    painter.line_segment(
        [
            egui::pos2(r.max.x - 4.0, r.min.y),
            egui::pos2(r.max.x, r.min.y + 4.0),
        ],
        egui::Stroke::new(1.0_f32, color),
    );
}

pub fn get_extension_color(theme: &FileTheme, name: &str) -> egui::Color32 {
    let ext = PathBuf::from(name)
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_lowercase())
        .unwrap_or_default();
    if ext.is_empty() {
        return egui::Color32::from_gray(150);
    }
    if let Some(hex) = theme.extension_colors.get(&ext) {
        if let Some(color) = hex_to_color(hex) {
            return color;
        }
    }
    let mut hash: u32 = 0;
    for b in ext.bytes() {
        hash = hash.wrapping_mul(31).wrapping_add(b as u32);
    }
    egui::ecolor::Hsva::new((hash % 360) as f32 / 360.0, 0.6, 0.8, 1.0).into()
}

pub fn hex_to_color(hex: &str) -> Option<egui::Color32> {
    let hex = hex.trim_start_matches('#');
    if hex.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some(egui::Color32::from_rgb(r, g, b))
}

pub fn format_size(bytes: u64) -> String {
    if bytes == 0 {
        return "0 B".to_string();
    }
    let units = ["B", "KB", "MB", "GB", "TB"];
    let i = (bytes as f64).log(1024.0).floor() as usize;
    let idx = i.min(4);
    let p = 1024_u64.pow(idx as u32);
    format!("{:.1} {}", bytes as f64 / p as f64, units[idx])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_to_color_parses_valid_and_rejects_invalid() {
        assert_eq!(
            hex_to_color("#FF8000"),
            Some(egui::Color32::from_rgb(255, 128, 0))
        );
        assert_eq!(
            hex_to_color("00ff10"),
            Some(egui::Color32::from_rgb(0, 255, 16))
        );
        assert!(hex_to_color("#FFF").is_none());
        assert!(hex_to_color("zzzzzz").is_none());
    }

    #[test]
    fn format_size_formats_units() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(512), "512.0 B");
        assert_eq!(format_size(1024), "1.0 KB");
        assert_eq!(format_size(1024 * 1024), "1.0 MB");
    }
}
