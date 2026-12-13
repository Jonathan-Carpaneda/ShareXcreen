use eframe::egui::{self, Color32, CornerRadius, FontData, FontFamily, Pos2, Rect, Stroke, Vec2};
use std::path::Path;
use std::sync::Arc;

/// Vibrant green live indicator shared across live pills, stream tabs, logo glint, and tray badge.
pub const LIVE_GREEN: Color32 = Color32::from_rgb(34, 197, 94);
/// Amber/yellow indicator shown while establishing a connection (`CONECTANDO`).
pub const CONNECTING_YELLOW: Color32 = Color32::from_rgb(234, 179, 8);

/// Dynamic monochrome Black & White theme supporting smooth Dark (Lua) <-> Light (Sol) interpolation.
#[derive(Debug, Clone, Copy)]
pub struct Theme {
    pub bg: Color32,
    pub surface: Color32,
    pub surface_elevated: Color32,
    pub well: Color32,
    pub border: Color32,
    pub border_strong: Color32,
    pub specular: Color32,
    pub accent: Color32,
    pub accent_fg: Color32,
    pub accent_subtle: Color32,
    pub text_primary: Color32,
    pub text_secondary: Color32,
    pub text_muted: Color32,
    pub shadow_color: Color32,
    pub is_light: bool,
}

impl Theme {
    pub fn dark() -> Self {
        Self {
            bg: Color32::from_rgb(9, 9, 11),
            surface: Color32::from_rgb(18, 18, 21),
            surface_elevated: Color32::from_rgb(28, 28, 33),
            well: Color32::from_rgb(13, 13, 16),
            border: Color32::from_rgb(39, 39, 42),
            border_strong: Color32::from_rgb(63, 63, 70),
            specular: Color32::from_rgb(48, 48, 54),
            accent: Color32::from_rgb(250, 250, 250),
            accent_fg: Color32::from_rgb(9, 9, 11),
            accent_subtle: Color32::from_rgb(31, 31, 36),
            text_primary: Color32::from_rgb(250, 250, 250),
            text_secondary: Color32::from_rgb(161, 161, 170),
            text_muted: Color32::from_rgb(113, 113, 122),
            shadow_color: Color32::from_black_alpha(95),
            is_light: false,
        }
    }

    pub fn light() -> Self {
        Self {
            bg: Color32::from_rgb(244, 244, 246),
            surface: Color32::from_rgb(255, 255, 255),
            surface_elevated: Color32::from_rgb(235, 235, 240),
            well: Color32::from_rgb(234, 234, 239),
            border: Color32::from_rgb(220, 220, 226),
            border_strong: Color32::from_rgb(184, 184, 194),
            specular: Color32::from_rgb(255, 255, 255),
            accent: Color32::from_rgb(17, 17, 20),
            accent_fg: Color32::from_rgb(255, 255, 255),
            accent_subtle: Color32::from_rgb(230, 230, 236),
            text_primary: Color32::from_rgb(9, 9, 11),
            text_secondary: Color32::from_rgb(82, 82, 91),
            text_muted: Color32::from_rgb(113, 113, 122),
            shadow_color: Color32::from_black_alpha(22),
            is_light: true,
        }
    }

    pub fn interpolate(t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        if t <= 0.001 {
            return Self::dark();
        }
        if t >= 0.999 {
            return Self::light();
        }
        let d = Self::dark();
        let l = Self::light();
        Self {
            bg: lerp_color(d.bg, l.bg, t),
            surface: lerp_color(d.surface, l.surface, t),
            surface_elevated: lerp_color(d.surface_elevated, l.surface_elevated, t),
            well: lerp_color(d.well, l.well, t),
            border: lerp_color(d.border, l.border, t),
            border_strong: lerp_color(d.border_strong, l.border_strong, t),
            specular: lerp_color(d.specular, l.specular, t),
            accent: lerp_color(d.accent, l.accent, t),
            accent_fg: lerp_color(d.accent_fg, l.accent_fg, t),
            accent_subtle: lerp_color(d.accent_subtle, l.accent_subtle, t),
            text_primary: lerp_color(d.text_primary, l.text_primary, t),
            text_secondary: lerp_color(d.text_secondary, l.text_secondary, t),
            text_muted: lerp_color(d.text_muted, l.text_muted, t),
            shadow_color: lerp_color(d.shadow_color, l.shadow_color, t),
            is_light: t >= 0.5,
        }
    }
}

#[inline]
pub fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let inv = 1.0 - t;
    Color32::from_rgba_unmultiplied(
        (a.r() as f32 * inv + b.r() as f32 * t).round() as u8,
        (a.g() as f32 * inv + b.g() as f32 * t).round() as u8,
        (a.b() as f32 * inv + b.b() as f32 * t).round() as u8,
        (a.a() as f32 * inv + b.a() as f32 * t).round() as u8,
    )
}

#[inline]
pub fn with_alpha(c: Color32, alpha: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), alpha)
}

pub fn install_windows_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();

    let prop_candidates = [
        r"C:\Windows\Fonts\SegUIVar.ttf",
        r"C:\Windows\Fonts\segoeui.ttf",
    ];
    for path in prop_candidates {
        if Path::new(path).exists() {
            if let Ok(bytes) = std::fs::read(path) {
                fonts
                    .font_data
                    .insert("win_ui".to_owned(), Arc::new(FontData::from_owned(bytes)));
                if let Some(list) = fonts.families.get_mut(&FontFamily::Proportional) {
                    list.insert(0, "win_ui".to_owned());
                }
                break;
            }
        }
    }

    let mono_candidates = [
        r"C:\Windows\Fonts\CascadiaMono.ttf",
        r"C:\Windows\Fonts\consola.ttf",
    ];
    for path in mono_candidates {
        if Path::new(path).exists() {
            if let Ok(bytes) = std::fs::read(path) {
                fonts
                    .font_data
                    .insert("win_mono".to_owned(), Arc::new(FontData::from_owned(bytes)));
                if let Some(list) = fonts.families.get_mut(&FontFamily::Monospace) {
                    list.insert(0, "win_mono".to_owned());
                }
                break;
            }
        }
    }

    ctx.set_fonts(fonts);
}

pub fn apply_theme_visuals(ctx: &egui::Context, theme: &Theme) {
    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = Vec2::new(10.0, 10.0);
    style.spacing.button_padding = Vec2::new(14.0, 8.0);
    style.spacing.window_margin = egui::Margin::same(16);
    style.spacing.slider_width = 160.0;
    style.spacing.interact_size = Vec2::new(40.0, 28.0);

    let mut visuals = if theme.is_light {
        egui::Visuals::light()
    } else {
        egui::Visuals::dark()
    };
    visuals.dark_mode = !theme.is_light;
    visuals.panel_fill = Color32::TRANSPARENT;
    visuals.window_fill = theme.surface;
    visuals.extreme_bg_color = theme.well;
    visuals.faint_bg_color = theme.accent_subtle;
    visuals.code_bg_color = theme.well;
    visuals.override_text_color = Some(theme.text_primary);
    visuals.selection.bg_fill = with_alpha(theme.accent, 55);
    visuals.selection.stroke = Stroke::new(1.2_f32, theme.accent);

    visuals.window_corner_radius = CornerRadius::same(16);
    visuals.menu_corner_radius = CornerRadius::same(12);
    visuals.window_stroke = Stroke::new(1.0_f32, theme.border);
    visuals.window_shadow = egui::Shadow {
        offset: [0, 8],
        blur: 24,
        spread: 0,
        color: theme.shadow_color,
    };

    visuals.widgets.noninteractive.bg_fill = theme.surface;
    visuals.widgets.noninteractive.weak_bg_fill = theme.surface;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, theme.border);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, theme.text_secondary);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(10);

    visuals.widgets.inactive.bg_fill = theme.surface_elevated;
    visuals.widgets.inactive.weak_bg_fill = theme.surface_elevated;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, theme.border);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, theme.text_primary);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(10);

    let hovered_fill = lerp_color(theme.surface_elevated, theme.accent, 0.10);
    visuals.widgets.hovered.bg_fill = hovered_fill;
    visuals.widgets.hovered.weak_bg_fill = hovered_fill;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.2_f32, theme.border_strong);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.2_f32, theme.text_primary);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(10);

    let active_fill = lerp_color(theme.surface_elevated, theme.accent, 0.18);
    visuals.widgets.active.bg_fill = active_fill;
    visuals.widgets.active.weak_bg_fill = active_fill;
    visuals.widgets.active.bg_stroke = Stroke::new(1.5_f32, theme.accent);
    visuals.widgets.active.fg_stroke = Stroke::new(1.5_f32, theme.text_primary);
    visuals.widgets.active.corner_radius = CornerRadius::same(10);

    style.visuals = visuals;
    ctx.set_style(style);
}

/// Procedurally renders a crisp monochrome squircle window/taskbar icon at any square resolution.
pub fn generate_app_icon_rgba(size: u32) -> Vec<u8> {
    let sz = size.max(1) as usize;
    let mut rgba = vec![0u8; sz * sz * 4];

    for y in 0..sz {
        for x in 0..sz {
            let nx = (x as f32 + 0.5) / sz as f32 * 2.0 - 1.0;
            let ny = (y as f32 + 0.5) / sz as f32 * 2.0 - 1.0;

            let p = 3.4f32;
            let sq_dist = (nx.abs().powf(p) + ny.abs().powf(p)).powf(1.0 / p);
            let outer_alpha = ((0.95 - sq_dist) * 28.0).clamp(0.0, 1.0);
            if outer_alpha <= 0.0 {
                continue;
            }

            let mut lum = 14.0f32;
            let ring_dist = (sq_dist - 0.88).abs();
            let ring = (1.0 - ring_dist * 24.0).clamp(0.0, 1.0);
            lum += ring * 75.0;

            if nx.abs() < 0.54 && ny.abs() < 0.54 {
                let d1 = ((nx - ny) * std::f32::consts::FRAC_1_SQRT_2).abs();
                let d2 = ((nx + ny) * std::f32::consts::FRAC_1_SQRT_2).abs();
                let arm1 = (1.0 - (d1 - 0.075).max(0.0) * 22.0).clamp(0.0, 1.0);
                let arm2 = (1.0 - (d2 - 0.075).max(0.0) * 22.0).clamp(0.0, 1.0);
                let mark = arm1.max(arm2 * 0.72);
                lum = lum * (1.0 - mark) + 248.0 * mark;
            }

            let c = lum.clamp(0.0, 255.0) as u8;
            let idx = (y * sz + x) * 4;
            rgba[idx] = c;
            rgba[idx + 1] = c;
            rgba[idx + 2] = c;
            rgba[idx + 3] = (outer_alpha * 255.0).round() as u8;
        }
    }

    rgba
}

/// Procedurally renders a crisp 64x64 monochrome squircle window/taskbar icon.
pub fn generate_app_icon() -> egui::IconData {
    let size = 64u32;
    egui::IconData {
        rgba: generate_app_icon_rgba(size),
        width: size,
        height: size,
    }
}

/// Builds a multi-resolution Windows `.ico` container (16, 32, 48, 64, 256 px PNG entries).
pub fn build_app_ico_bytes() -> anyhow::Result<Vec<u8>> {
    use image::codecs::png::PngEncoder;
    use image::{ExtendedColorType, ImageEncoder};

    const SIZES: [u32; 5] = [16, 32, 48, 64, 256];
    let mut png_blobs: Vec<Vec<u8>> = Vec::with_capacity(SIZES.len());
    for &sz in &SIZES {
        let rgba = generate_app_icon_rgba(sz);
        let mut png = Vec::new();
        PngEncoder::new(&mut png).write_image(&rgba, sz, sz, ExtendedColorType::Rgba8)?;
        png_blobs.push(png);
    }

    let count = SIZES.len() as u16;
    let mut out = Vec::with_capacity(6 + SIZES.len() * 16 + png_blobs.iter().map(Vec::len).sum::<usize>());
    // ICONDIR header: reserved=0, type=1 (icon), count=5
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());

    let mut offset = (6 + SIZES.len() * 16) as u32;
    for (&sz, png) in SIZES.iter().zip(png_blobs.iter()) {
        let dim = if sz >= 256 { 0u8 } else { sz as u8 };
        out.push(dim); // bWidth
        out.push(dim); // bHeight
        out.push(0);   // bColorCount
        out.push(0);   // bReserved
        out.extend_from_slice(&1u16.to_le_bytes()); // wPlanes
        out.extend_from_slice(&32u16.to_le_bytes()); // wBitCount
        out.extend_from_slice(&(png.len() as u32).to_le_bytes()); // dwBytesInRes
        out.extend_from_slice(&offset.to_le_bytes()); // dwImageOffset
        offset += png.len() as u32;
    }

    for png in png_blobs {
        out.extend_from_slice(&png);
    }
    Ok(out)
}

/// Generates the 64x64 app icon with a bright green live indicator badge in the bottom-right corner.
pub fn generate_live_app_icon() -> egui::IconData {
    let mut icon = generate_app_icon();
    let size = icon.width as usize;
    let cx = 49.5f32;
    let cy = 49.5f32;
    let outer_r = 14.0f32;
    let inner_r = 10.2f32;

    for y in 0..size {
        for x in 0..size {
            let dx = (x as f32 + 0.5) - cx;
            let dy = (y as f32 + 0.5) - cy;
            let dist = (dx * dx + dy * dy).sqrt();
            let ring_alpha = (outer_r - dist + 0.8).clamp(0.0, 1.0);
            if ring_alpha <= 0.0 {
                continue;
            }
            let green_mix = (inner_r - dist + 0.8).clamp(0.0, 1.0);

            let idx = (y * size + x) * 4;
            let base_r = icon.rgba[idx] as f32;
            let base_g = icon.rgba[idx + 1] as f32;
            let base_b = icon.rgba[idx + 2] as f32;
            let base_a = icon.rgba[idx + 3] as f32 / 255.0;

            let badge_r = 14.0 * (1.0 - green_mix) + (LIVE_GREEN.r() as f32) * green_mix;
            let badge_g = 15.0 * (1.0 - green_mix) + (LIVE_GREEN.g() as f32) * green_mix;
            let badge_b = 18.0 * (1.0 - green_mix) + (LIVE_GREEN.b() as f32) * green_mix;

            let out_a = (base_a + ring_alpha * (1.0 - base_a)).clamp(0.0, 1.0);
            if out_a > 0.0 {
                let premul_r = base_r * base_a * (1.0 - ring_alpha) + badge_r * ring_alpha;
                let premul_g = base_g * base_a * (1.0 - ring_alpha) + badge_g * ring_alpha;
                let premul_b = base_b * base_a * (1.0 - ring_alpha) + badge_b * ring_alpha;
                icon.rgba[idx] = (premul_r / out_a).round().clamp(0.0, 255.0) as u8;
                icon.rgba[idx + 1] = (premul_g / out_a).round().clamp(0.0, 255.0) as u8;
                icon.rgba[idx + 2] = (premul_b / out_a).round().clamp(0.0, 255.0) as u8;
                icon.rgba[idx + 3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }

    icon
}

/// Paints a completely clean, orb-free solid matte backdrop.
pub fn paint_backdrop(painter: &egui::Painter, rect: Rect, theme: &Theme) {
    painter.rect_filled(rect, CornerRadius::ZERO, theme.bg);
}

/// Paints the minimalist monochrome ShareXcreen geometric prism-X emblem (no background orbs).
pub fn paint_brand_logo(
    painter: &egui::Painter,
    center: Pos2,
    radius: f32,
    time: f64,
    is_live: bool,
    theme: &Theme,
) {
    let box_rect = Rect::from_center_size(center, Vec2::splat(radius * 1.9));
    let rounding = CornerRadius::same((radius * 0.50) as u8);
    painter.rect_filled(box_rect, rounding, theme.surface_elevated);
    painter.rect_stroke(
        box_rect,
        rounding,
        Stroke::new(
            1.2_f32,
            if is_live {
                theme.accent
            } else {
                theme.border_strong
            },
        ),
        egui::StrokeKind::Inside,
    );

    let arm = radius * 0.46;
    let stroke_w = (radius * 0.19).max(2.0);
    painter.line_segment(
        [
            Pos2::new(center.x - arm, center.y - arm),
            Pos2::new(center.x + arm, center.y + arm),
        ],
        Stroke::new(stroke_w, theme.text_primary),
    );
    painter.line_segment(
        [
            Pos2::new(center.x + arm, center.y - arm),
            Pos2::new(center.x - arm, center.y + arm),
        ],
        Stroke::new(stroke_w, theme.text_secondary),
    );
    painter.circle_filled(center, stroke_w * 0.42, theme.text_primary);

    // Subtle orbiting glint dot along emblem perimeter when live
    if is_live {
        let angle = (time * 1.6) as f32;
        let orbit_r = radius * 0.74;
        let glint = Pos2::new(
            center.x + angle.cos() * orbit_r,
            center.y + angle.sin() * orbit_r,
        );
        painter.circle_filled(glint, (radius * 0.11).max(1.5), LIVE_GREEN);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_icon_is_valid_64x64_rgba() {
        let icon = generate_app_icon();
        assert_eq!(icon.width, 64);
        assert_eq!(icon.height, 64);
        assert_eq!(icon.rgba.len(), 64 * 64 * 4);
        let center_idx = (32 * 64 + 32) * 4;
        assert!(icon.rgba[center_idx + 3] > 200);
        // Monochrome: R == G == B
        assert_eq!(icon.rgba[center_idx], icon.rgba[center_idx + 1]);
        assert_eq!(icon.rgba[center_idx + 1], icon.rgba[center_idx + 2]);
    }

    #[test]
    fn live_app_icon_has_green_badge_in_bottom_right() {
        let icon = generate_live_app_icon();
        assert_eq!(icon.width, 64);
        assert_eq!(icon.height, 64);
        let badge_idx = (50 * 64 + 50) * 4;
        let r = icon.rgba[badge_idx];
        let g = icon.rgba[badge_idx + 1];
        let b = icon.rgba[badge_idx + 2];
        let a = icon.rgba[badge_idx + 3];
        assert!(a > 240);
        assert!(g > 180 && g > r * 2 && g > b);
    }

    #[test]
    fn app_ico_has_valid_header_and_five_png_entries() {
        let bytes = build_app_ico_bytes().expect("build_app_ico_bytes should succeed");
        assert!(bytes.len() > 6 + 5 * 16);
        assert_eq!(&bytes[0..6], &[0, 0, 1, 0, 5, 0]);
        let ico_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/sharexcreen.ico");
        assert!(
            ico_path.exists(),
            "Expected assets/sharexcreen.ico at {}",
            ico_path.display()
        );
        let disk = std::fs::read(&ico_path).expect("read assets/sharexcreen.ico");
        assert_eq!(&disk[0..6], &[0, 0, 1, 0, 5, 0]);
    }

    #[test]
    fn theme_dark_and_light_have_high_contrast_and_interpolate() {
        let dark = Theme::dark();
        let light = Theme::light();
        let mid = Theme::interpolate(0.5);

        assert!(!dark.is_light);
        assert!(light.is_light);
        assert!(dark.bg.r() < 20 && dark.text_primary.r() > 240);
        assert!(light.bg.r() > 235 && light.text_primary.r() < 20);
        assert!(mid.bg.r() > 100 && mid.bg.r() < 160);
    }
}
