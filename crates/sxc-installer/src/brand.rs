use eframe::egui::{self, Color32, CornerRadius, FontData, FontFamily, Pos2, Rect, Sense, Stroke, Vec2};
use std::path::Path;
use std::sync::Arc;

/// Vibrant green active/success indicator matching ShareXcreen's brand system.
pub const LIVE_GREEN: Color32 = Color32::from_rgb(34, 197, 94);
/// Amber/yellow indicator shown for connecting/warning states.
pub const CONNECTING_YELLOW: Color32 = Color32::from_rgb(234, 179, 8);

/// Dynamic monochrome Black & White theme supporting Dark (Lua) <-> Light (Sol) interpolation.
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
    let mix = |c0: u8, c1: u8| -> u8 {
        ((c0 as f32) + ((c1 as f32) - (c0 as f32)) * t)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    Color32::from_rgba_unmultiplied(mix(a.r(), b.r()), mix(a.g(), b.g()), mix(a.b(), b.b()), mix(a.a(), b.a()))
}

#[inline]
pub fn with_alpha(c: Color32, alpha: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), alpha)
}

/// Damped harmonic spring for fluid UI motion.
#[derive(Debug, Clone, Copy)]
pub struct Spring {
    pub value: f32,
    pub velocity: f32,
    pub target: f32,
    stiffness: f32,
    damping: f32,
}

impl Spring {
    pub fn snappy(initial: f32) -> Self {
        Self {
            value: initial,
            velocity: 0.0,
            target: initial,
            stiffness: 340.0,
            damping: 30.0,
        }
    }

    pub fn smooth(initial: f32) -> Self {
        Self {
            value: initial,
            velocity: 0.0,
            target: initial,
            stiffness: 170.0,
            damping: 24.0,
        }
    }

    pub fn set_target(&mut self, target: f32) {
        self.target = target;
    }

    pub fn snap(&mut self, value: f32) {
        self.value = value;
        self.target = value;
        self.velocity = 0.0;
    }

    pub fn step(&mut self, dt: f32) -> f32 {
        let mut remaining = dt.clamp(0.0, 0.08);
        while remaining > 0.0 {
            let h = remaining.min(1.0 / 120.0);
            let disp = self.value - self.target;
            let accel = -self.stiffness * disp - self.damping * self.velocity;
            self.velocity += accel * h;
            self.value += self.velocity * h;
            remaining -= h;
        }
        if self.is_settled() {
            self.value = self.target;
            self.velocity = 0.0;
        }
        self.value
    }

    pub fn is_settled(&self) -> bool {
        (self.value - self.target).abs() < 0.002 && self.velocity.abs() < 0.005
    }
}

pub fn install_windows_fonts(ctx: &egui::Context) {
    let candidates = [
        r"C:\Windows\Fonts\segoeui.ttf",
        r"C:\Windows\Fonts\segoeuib.ttf",
        r"C:\Windows\Fonts\consola.ttf",
    ];
    let mut fonts = egui::FontDefinitions::default();
    if let Ok(bytes) = std::fs::read(Path::new(candidates[0])) {
        fonts
            .font_data
            .insert("segoe_ui".to_string(), Arc::new(FontData::from_owned(bytes)));
        fonts
            .families
            .entry(FontFamily::Proportional)
            .or_default()
            .insert(0, "segoe_ui".to_string());
    }
    if let Ok(bytes) = std::fs::read(Path::new(candidates[2])) {
        fonts
            .font_data
            .insert("consolas".to_string(), Arc::new(FontData::from_owned(bytes)));
        fonts
            .families
            .entry(FontFamily::Monospace)
            .or_default()
            .insert(0, "consolas".to_string());
    }
    ctx.set_fonts(fonts);
}

pub fn apply_theme_visuals(ctx: &egui::Context, theme: &Theme) {
    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = egui::vec2(8.0, 6.0);
    style.spacing.button_padding = egui::vec2(14.0, 8.0);
    style.spacing.window_margin = egui::Margin::same(16);

    let mut visuals = if theme.is_light {
        egui::Visuals::light()
    } else {
        egui::Visuals::dark()
    };
    visuals.window_fill = theme.surface;
    visuals.panel_fill = theme.bg;
    visuals.extreme_bg_color = theme.well;
    visuals.faint_bg_color = theme.surface_elevated;
    visuals.override_text_color = Some(theme.text_primary);
    visuals.selection.bg_fill = theme.accent;
    visuals.selection.stroke = Stroke::new(1.0_f32, theme.accent_fg);
    visuals.window_stroke = Stroke::new(1.0_f32, theme.border);
    visuals.window_corner_radius = CornerRadius::same(16);

    visuals.widgets.noninteractive.bg_fill = theme.surface;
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

pub fn generate_app_icon() -> egui::IconData {
    let size = 64usize;
    let mut rgba = vec![0u8; size * size * 4];
    for y in 0..size {
        for x in 0..size {
            let nx = (x as f32 + 0.5) / size as f32 * 2.0 - 1.0;
            let ny = (y as f32 + 0.5) / size as f32 * 2.0 - 1.0;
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
            let idx = (y * size + x) * 4;
            rgba[idx] = c;
            rgba[idx + 1] = c;
            rgba[idx + 2] = c;
            rgba[idx + 3] = (outer_alpha * 255.0).round() as u8;
        }
    }
    egui::IconData {
        rgba,
        width: size as u32,
        height: size as u32,
    }
}

pub fn paint_brand_logo(
    painter: &egui::Painter,
    center: Pos2,
    radius: f32,
    time: f64,
    is_active: bool,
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
            if is_active {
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

    if is_active {
        let angle = (time * 2.4) as f32;
        let orbit_r = radius * 0.74;
        let glint = Pos2::new(
            center.x + angle.cos() * orbit_r,
            center.y + angle.sin() * orbit_r,
        );
        painter.circle_filled(glint, (radius * 0.12).max(1.8), LIVE_GREEN);
    }
}

pub fn glass_card<R>(
    ui: &mut egui::Ui,
    theme: &Theme,
    highlighted: bool,
    add_contents: impl FnOnce(&mut egui::Ui) -> R,
) -> R {
    let border = if highlighted {
        theme.border_strong
    } else {
        theme.border
    };
    let frame = egui::Frame::NONE
        .fill(theme.surface)
        .corner_radius(CornerRadius::same(16))
        .inner_margin(egui::Margin::same(16))
        .stroke(Stroke::new(1.0_f32, border))
        .shadow(egui::epaint::Shadow {
            offset: [0, 8],
            blur: 22,
            spread: 0,
            color: theme.shadow_color,
        });

    let inner_ret = frame.show(ui, |ui| {
        let rect = ui.max_rect();
        ui.painter().line_segment(
            [
                Pos2::new(rect.left() + 18.0, rect.top() + 0.5),
                Pos2::new(rect.right() - 18.0, rect.top() + 0.5),
            ],
            Stroke::new(1.0_f32, theme.specular),
        );
        add_contents(ui)
    });
    inner_ret.inner
}

pub fn hero_action_button(
    ui: &mut egui::Ui,
    id_salt: &str,
    label: &str,
    danger: bool,
    press_spring: &mut Spring,
    theme: &Theme,
) -> bool {
    hero_action_button_enabled(ui, id_salt, label, danger, true, press_spring, theme)
}

pub fn hero_action_button_enabled(
    ui: &mut egui::Ui,
    _id_salt: &str,
    label: &str,
    danger: bool,
    enabled: bool,
    press_spring: &mut Spring,
    theme: &Theme,
) -> bool {
    let desired = Vec2::new(ui.available_width().max(180.0), 42.0);
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (base_rect, resp) = ui.allocate_exact_size(desired, sense);
    if enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }

    let target_scale = if !enabled {
        1.0
    } else if resp.is_pointer_button_down_on() {
        0.972
    } else if resp.hovered() {
        1.01
    } else {
        1.0
    };
    press_spring.set_target(target_scale);

    let scale = press_spring.value;
    let rect = Rect::from_center_size(base_rect.center(), base_rect.size() * scale);
    let painter = ui.painter();

    let (fill, border, text_col) = if !enabled {
        (theme.surface_elevated, theme.border, theme.text_muted)
    } else if danger {
        let danger_col = Color32::from_rgb(242, 95, 92);
        (
            with_alpha(danger_col, if resp.hovered() { 38 } else { 22 }),
            with_alpha(danger_col, 110),
            danger_col,
        )
    } else {
        let f = if resp.hovered() {
            lerp_color(theme.accent, theme.text_secondary, 0.14)
        } else {
            theme.accent
        };
        (f, theme.accent, theme.accent_fg)
    };

    painter.rect_filled(rect, CornerRadius::same(21), fill);
    painter.rect_stroke(
        rect,
        CornerRadius::same(21),
        Stroke::new(1.2_f32, border),
        egui::StrokeKind::Inside,
    );
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        label,
        egui::FontId::proportional(14.0),
        text_col,
    );

    enabled && resp.clicked()
}

pub fn ios_toggle(
    ui: &mut egui::Ui,
    on: &mut bool,
    knob_spring: &mut Spring,
    theme: &Theme,
) -> bool {
    let desired = Vec2::new(46.0, 26.0);
    let (rect, resp) = ui.allocate_exact_size(desired, Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }

    let mut changed = false;
    if resp.clicked() {
        *on = !*on;
        changed = true;
    }

    knob_spring.set_target(if *on { 1.0 } else { 0.0 });
    let t = knob_spring.value.clamp(0.0, 1.0);

    let track_col = lerp_color(theme.border_strong, theme.accent, t);
    let knob_col = lerp_color(theme.text_primary, theme.accent_fg, t);

    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(13), track_col);
    painter.rect_stroke(
        rect,
        CornerRadius::same(13),
        Stroke::new(1.0_f32, theme.border),
        egui::StrokeKind::Inside,
    );

    let start_x = rect.left() + 13.0;
    let end_x = rect.right() - 13.0;
    let knob_center = Pos2::new(start_x + (end_x - start_x) * t, rect.center().y);
    painter.circle_filled(knob_center, 9.5, knob_col);

    changed
}

pub fn theme_toggle_button(
    ui: &mut egui::Ui,
    is_light: &mut bool,
    theme_spring: &mut Spring,
    theme: &Theme,
) -> bool {
    let desired = Vec2::splat(32.0);
    let (rect, resp) = ui.allocate_exact_size(desired, Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }

    let mut toggled = false;
    if resp.clicked() {
        *is_light = !*is_light;
        toggled = true;
    }

    let t = theme_spring.value.clamp(0.0, 1.0);
    let painter = ui.painter();
    painter.circle_filled(rect.center(), 15.5, theme.surface_elevated);
    painter.circle_stroke(
        rect.center(),
        15.5,
        Stroke::new(
            1.0_f32,
            if resp.hovered() {
                theme.border_strong
            } else {
                theme.border
            },
        ),
    );

    let icon_center = rect.center();
    let rot = t * std::f32::consts::PI * 0.5;

    let moon_alpha = ((1.0 - t * 1.4).clamp(0.0, 1.0) * 255.0) as u8;
    if moon_alpha > 4 {
        let col = with_alpha(theme.text_primary, moon_alpha);
        painter.circle_filled(icon_center, 6.4, col);
        let cut_offset = Vec2::new(3.2 * (1.0 - t), -2.6 * (1.0 - t));
        painter.circle_filled(
            icon_center + cut_offset,
            5.1,
            with_alpha(theme.surface_elevated, moon_alpha),
        );
    }

    let sun_alpha = (((t - 0.35) / 0.65).clamp(0.0, 1.0) * 255.0) as u8;
    if sun_alpha > 4 {
        let col = with_alpha(theme.text_primary, sun_alpha);
        let r_core = 3.7 * (0.6 + 0.4 * t);
        painter.circle_filled(icon_center, r_core, col);
        for i in 0..8 {
            let a = rot + (i as f32) * std::f32::consts::FRAC_PI_4;
            let dir = Vec2::new(a.cos(), a.sin());
            painter.line_segment(
                [icon_center + dir * 5.3, icon_center + dir * 7.8],
                Stroke::new(1.4_f32, col),
            );
        }
    }

    let _ = resp.on_hover_text("Alternar tema Sol / Lua");
    toggled
}

pub fn status_pill_colored(
    ui: &mut egui::Ui,
    text: &str,
    inverted: bool,
    pulse_time: Option<f64>,
    dot_color: Color32,
    theme: &Theme,
) {
    let fg = if inverted {
        theme.accent_fg
    } else {
        theme.text_primary
    };
    let bg = if inverted {
        theme.accent
    } else {
        theme.surface_elevated
    };
    let border_col = if inverted { theme.accent } else { theme.border };

    let font = egui::FontId::proportional(12.0);
    let galley = ui.painter().layout_no_wrap(text.to_string(), font, fg);
    let dot_space = if pulse_time.is_some() { 13.0 } else { 0.0 };
    let desired = Vec2::new(galley.size().x + 20.0 + dot_space, 26.0);
    let (rect, _) = ui.allocate_exact_size(desired, Sense::hover());

    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(13), bg);
    painter.rect_stroke(
        rect,
        CornerRadius::same(13),
        Stroke::new(1.0_f32, border_col),
        egui::StrokeKind::Inside,
    );

    let mut text_x = rect.left() + 10.0;
    if let Some(t) = pulse_time {
        let breath = ((t * 3.2).sin() * 0.5 + 0.5) as f32;
        let dot_pos = Pos2::new(rect.left() + 13.0, rect.center().y);
        painter.circle_filled(dot_pos, 3.0 + breath * 1.4, dot_color);
        text_x += dot_space;
    }

    painter.galley(
        Pos2::new(text_x, rect.center().y - galley.size().y * 0.5),
        galley,
        fg,
    );
}
