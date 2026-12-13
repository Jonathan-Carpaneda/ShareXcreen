use eframe::egui::{self, Color32, CornerRadius, Pos2, Rect, Sense, Stroke, Vec2};
use sxc_core::account::initials_for_name;
use sxc_core::protocol::PeerSummary;

use crate::avatar::AvatarTextureCache;
use crate::brand::{
    lerp_color, paint_brand_logo, with_alpha, Theme, CONNECTING_YELLOW, LIVE_GREEN,
};
use crate::motion::{Spring, ToastKind, ToastState};

/// Minimalist monochrome card with clean hairline border and subtle 1px specular top edge.
pub fn glass_card(
    ui: &mut egui::Ui,
    theme: &Theme,
    highlighted: bool,
    add_contents: impl FnOnce(&mut egui::Ui),
) {
    let border_color = if highlighted {
        theme.border_strong
    } else {
        theme.border
    };

    let frame = egui::Frame::NONE
        .fill(theme.surface)
        .corner_radius(CornerRadius::same(16))
        .inner_margin(egui::Margin::same(18))
        .stroke(Stroke::new(1.0_f32, border_color))
        .shadow(egui::Shadow {
            offset: [0, 6],
            blur: 18,
            spread: 0,
            color: theme.shadow_color,
        });

    let inner_resp = frame.show(ui, add_contents);
    let rect = inner_resp.response.rect;

    let top_y = rect.top() + 1.0;
    ui.painter().line_segment(
        [
            Pos2::new(rect.left() + 16.0, top_y),
            Pos2::new(rect.right() - 16.0, top_y),
        ],
        Stroke::new(1.0_f32, theme.specular),
    );
}

/// Apple-style monochrome segmented control with a spring-sliding solid pill indicator.
#[allow(clippy::too_many_arguments)]
pub fn segmented_pill_bar<T: Copy + PartialEq>(
    ui: &mut egui::Ui,
    id_salt: &str,
    current: &mut T,
    items: &[(T, &str)],
    slide_spring: &mut Spring,
    item_width: f32,
    height: f32,
    theme: &Theme,
) -> bool {
    let count = items.len().max(1);
    let pad = 4.0;
    let total_w = item_width * count as f32 + pad * 2.0;
    let (track_rect, _) = ui.allocate_exact_size(Vec2::new(total_w, height), Sense::hover());

    ui.painter().rect_filled(
        track_rect,
        CornerRadius::same((height * 0.5) as u8),
        theme.well,
    );
    ui.painter().rect_stroke(
        track_rect,
        CornerRadius::same((height * 0.5) as u8),
        Stroke::new(1.0_f32, theme.border),
        egui::StrokeKind::Inside,
    );

    let active_idx = items.iter().position(|(v, _)| *v == *current).unwrap_or(0);
    slide_spring.set_target(active_idx as f32);

    let slide_idx = slide_spring.value.clamp(0.0, (count - 1) as f32);
    let pill_x = track_rect.left() + pad + slide_idx * item_width;
    let pill_rect = Rect::from_min_size(
        Pos2::new(pill_x, track_rect.top() + pad),
        Vec2::new(item_width, height - pad * 2.0),
    );
    let pill_radius = CornerRadius::same(((height - pad * 2.0) * 0.5) as u8);
    ui.painter().rect_filled(pill_rect, pill_radius, theme.accent);

    let mut changed = false;
    for (idx, (val, label)) in items.iter().enumerate() {
        let seg_rect = Rect::from_min_size(
            Pos2::new(track_rect.left() + pad + idx as f32 * item_width, track_rect.top()),
            Vec2::new(item_width, height),
        );
        let id = ui.make_persistent_id((id_salt, idx));
        let resp = ui.interact(seg_rect, id, Sense::click());
        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if resp.clicked() && *current != *val {
            *current = *val;
            slide_spring.set_target(idx as f32);
            changed = true;
        }

        let proximity = (1.0 - (slide_idx - idx as f32).abs()).clamp(0.0, 1.0);
        let text_color = lerp_color(theme.text_secondary, theme.accent_fg, proximity);
        ui.painter().text(
            seg_rect.center(),
            egui::Align2::CENTER_CENTER,
            *label,
            egui::FontId::proportional(13.5),
            text_color,
        );
    }

    changed
}

/// Crisp inverted monochrome CTA pill button with spring press compression (zero glow orbs).
pub fn hero_action_button(
    ui: &mut egui::Ui,
    _id_salt: &str,
    label: &str,
    is_live: bool,
    time: f64,
    press_spring: &mut Spring,
    theme: &Theme,
) -> bool {
    let desired = Vec2::new(ui.available_width().max(180.0), 42.0);
    let (base_rect, resp) = ui.allocate_exact_size(desired, Sense::click());

    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let target_scale = if resp.is_pointer_button_down_on() {
        0.965
    } else if resp.hovered() {
        1.01
    } else {
        1.0
    };
    press_spring.set_target(target_scale);

    let scale = press_spring.value;
    let rect = Rect::from_center_size(base_rect.center(), base_rect.size() * scale);
    let painter = ui.painter();

    // Subtle hairline pulse ring when live (no filled orbs)
    if is_live {
        let phase = ((time * 0.7) % 1.0) as f32;
        let expand = phase * 8.0;
        let alpha = ((1.0 - phase) * 90.0) as u8;
        painter.rect_stroke(
            rect.expand(expand),
            CornerRadius::same(22),
            Stroke::new(1.0_f32, with_alpha(theme.text_primary, alpha)),
            egui::StrokeKind::Inside,
        );
    }

    let (fill, border, text_col) = if is_live {
        let f = if resp.hovered() {
            theme.accent_subtle
        } else {
            theme.surface_elevated
        };
        (f, theme.accent, theme.text_primary)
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

    resp.clicked()
}

/// Smooth Apple-style monochrome pill toggle switch driven by a Spring.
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

    let knob_r = 9.5;
    let start_x = rect.left() + 13.0;
    let end_x = rect.right() - 13.0;
    let knob_x = start_x + (end_x - start_x) * t;
    let knob_center = Pos2::new(knob_x, rect.center().y);

    painter.circle_filled(knob_center, knob_r, knob_col);

    changed
}

/// Icon-only circular animated Sun / Moon ("Sol / Lua") theme inverter button.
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

    // Moon phase (visible as t -> 0)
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

    // Sun phase (visible as t -> 1)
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

/// Draws a crisp circular avatar (photo texture if available, otherwise monochrome initials monogram).
pub fn paint_avatar_circle(
    painter: &egui::Painter,
    rect: Rect,
    texture: Option<&egui::TextureHandle>,
    initials: &str,
    theme: &Theme,
) {
    let radius = rect.width().min(rect.height()) * 0.5;
    let center = rect.center();

    painter.circle_filled(center, radius, theme.surface_elevated);

    if let Some(tex) = texture {
        let img_rect = Rect::from_center_size(center, Vec2::splat(radius * 2.0));
        painter.image(
            tex.id(),
            img_rect,
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );
    } else {
        painter.text(
            center,
            egui::Align2::CENTER_CENTER,
            initials,
            egui::FontId::proportional((radius * 0.78).max(10.0)),
            theme.text_primary,
        );
    }

    painter.circle_stroke(center, radius, Stroke::new(1.2_f32, theme.border_strong));
}

/// Renders overlapping circular watcher avatars in the top-right corner of the Viewer video canvas.
/// Hovering any avatar reveals the watcher's nickname, virtual IP, and RTT.
pub fn paint_watchers_overlay(
    ui: &mut egui::Ui,
    canvas_rect: Rect,
    watchers: &[PeerSummary],
    avatar_cache: &mut AvatarTextureCache,
    ctx: &egui::Context,
    theme: &Theme,
) {
    if watchers.is_empty() {
        return;
    }

    let max_visible = 6usize;
    let shown = watchers.len().min(max_visible);
    let extra = watchers.len().saturating_sub(max_visible);

    let avatar_d = 30.0;
    let overlap = 9.0;
    let step = avatar_d - overlap;
    let extra_w = if extra > 0 { step } else { 0.0 };
    let avatars_w = avatar_d + ((shown.saturating_sub(1)) as f32) * step + extra_w;
    let pad_x = 10.0;
    let pad_y = 6.0;
    let pill_w = avatars_w + pad_x * 2.0 + 30.0;
    let pill_h = avatar_d + pad_y * 2.0;

    let overlay_rect = Rect::from_min_size(
        Pos2::new(canvas_rect.right() - pill_w - 14.0, canvas_rect.top() + 14.0),
        Vec2::new(pill_w, pill_h),
    );

    let painter = ui.painter_at(canvas_rect);
    painter.rect_filled(
        overlay_rect,
        CornerRadius::same((pill_h * 0.5) as u8),
        with_alpha(theme.surface, 232),
    );
    painter.rect_stroke(
        overlay_rect,
        CornerRadius::same((pill_h * 0.5) as u8),
        Stroke::new(1.0_f32, theme.border_strong),
        egui::StrokeKind::Inside,
    );

    // Count label on the left of avatars
    painter.text(
        Pos2::new(overlay_rect.left() + 14.0, overlay_rect.center().y),
        egui::Align2::LEFT_CENTER,
        format!("{}", watchers.len()),
        egui::FontId::monospace(12.0),
        theme.text_primary,
    );

    let start_x = overlay_rect.left() + 34.0;
    for (idx, peer) in watchers.iter().take(max_visible).enumerate() {
        let av_rect = Rect::from_min_size(
            Pos2::new(start_x + idx as f32 * step, overlay_rect.top() + pad_y),
            Vec2::splat(avatar_d),
        );
        let tex = peer
            .avatar_png
            .as_deref()
            .and_then(|png| avatar_cache.get_or_load(ctx, png));
        let initials = initials_for_name(&peer.peer_name);
        paint_avatar_circle(&painter, av_rect, tex, &initials, theme);

        let id = ui.make_persistent_id(("watcher_avatar", idx, &peer.virtual_ip));
        let resp = ui.interact(av_rect, id, Sense::hover());
        let tip = format!("{}  •  {} ({} ms)", peer.peer_name, peer.virtual_ip, peer.rtt_ms);
        resp.on_hover_text(tip);
    }

    if extra > 0 {
        let extra_rect = Rect::from_min_size(
            Pos2::new(start_x + shown as f32 * step, overlay_rect.top() + pad_y),
            Vec2::splat(avatar_d),
        );
        painter.circle_filled(extra_rect.center(), avatar_d * 0.5, theme.accent);
        painter.text(
            extra_rect.center(),
            egui::Align2::CENTER_CENTER,
            format!("+{extra}"),
            egui::FontId::monospace(11.0),
            theme.accent_fg,
        );
    }
}

/// Crisp monochrome status pill with optional breathing indicator dot.
pub fn status_pill(
    ui: &mut egui::Ui,
    text: &str,
    inverted: bool,
    pulse_time: Option<f64>,
    theme: &Theme,
) {
    status_pill_colored(ui, text, inverted, pulse_time, LIVE_GREEN, theme);
}

/// Crisp status pill with optional breathing indicator dot using a custom dot color.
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

/// Dynamic-Island floating toast notification centered at the top of the viewport.
pub fn paint_dynamic_toast(ctx: &egui::Context, toast: &ToastState, theme: &Theme) {
    let p = toast.progress();
    if p <= 0.01 || toast.message().is_empty() {
        return;
    }

    let screen = ctx.screen_rect();
    let y_offset = -48.0 + p * 64.0;
    let alpha = (p.clamp(0.0, 1.0) * 255.0) as u8;

    let (bg, fg, border) = match toast.kind() {
        ToastKind::Success => (theme.accent, theme.accent_fg, theme.accent),
        ToastKind::Info => (theme.surface_elevated, theme.text_primary, theme.border_strong),
        ToastKind::Warning => (theme.surface_elevated, theme.text_primary, theme.accent),
    };

    egui::Area::new(egui::Id::new("dynamic_island_toast"))
        .order(egui::Order::Foreground)
        .fixed_pos(Pos2::new(screen.center().x, y_offset))
        .pivot(egui::Align2::CENTER_TOP)
        .interactable(false)
        .show(ctx, |ui| {
            let font = egui::FontId::proportional(13.0);
            let galley = ui.painter().layout_no_wrap(
                toast.message().to_string(),
                font,
                with_alpha(fg, alpha),
            );
            let w = (galley.size().x + 48.0).max(180.0);
            let h = 34.0;
            let (rect, _) = ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());

            let painter = ui.painter();
            painter.rect_filled(
                rect,
                CornerRadius::same(17),
                with_alpha(bg, ((alpha as f32) * 0.96) as u8),
            );
            painter.rect_stroke(
                rect,
                CornerRadius::same(17),
                Stroke::new(1.2_f32, with_alpha(border, alpha)),
                egui::StrokeKind::Inside,
            );

            let dot = Pos2::new(rect.left() + 17.0, rect.center().y);
            let dot_col = if toast.kind() == ToastKind::Success {
                LIVE_GREEN
            } else {
                fg
            };
            painter.circle_filled(dot, 3.6, with_alpha(dot_col, alpha));

            painter.galley(
                Pos2::new(rect.left() + 30.0, rect.center().y - galley.size().y * 0.5),
                galley,
                with_alpha(fg, alpha),
            );
        });
}

/// Minimalist monochrome sonar canvas shown in the Viewer viewport while waiting for frames.
pub fn paint_viewer_idle_hero(
    ui: &mut egui::Ui,
    rect: Rect,
    time: f64,
    status: &str,
    theme: &Theme,
) {
    let painter = ui.painter_at(rect);
    let center = rect.center() - Vec2::new(0.0, 14.0);

    for i in 0..3 {
        let phase = ((time * 0.45 + i as f64 * 0.33) % 1.0) as f32;
        let radius = 34.0 + phase * 105.0;
        let alpha = ((1.0 - phase) * 42.0) as u8;
        painter.circle_stroke(
            center,
            radius,
            Stroke::new(1.0_f32, with_alpha(theme.text_secondary, alpha)),
        );
    }

    paint_brand_logo(&painter, center, 26.0, time, false, theme);

    painter.text(
        center + Vec2::new(0.0, 50.0),
        egui::Align2::CENTER_TOP,
        status,
        egui::FontId::proportional(14.0),
        theme.text_secondary,
    );
}

/// Crisp custom vector `X` close icon (avoids broken OS Unicode glyph boxes).
pub fn paint_close_x(painter: &egui::Painter, center: Pos2, radius: f32, color: Color32) {
    let stroke = Stroke::new(1.6_f32, color);
    painter.line_segment(
        [
            Pos2::new(center.x - radius, center.y - radius),
            Pos2::new(center.x + radius, center.y + radius),
        ],
        stroke,
    );
    painter.line_segment(
        [
            Pos2::new(center.x - radius, center.y + radius),
            Pos2::new(center.x + radius, center.y - radius),
        ],
        stroke,
    );
}

/// Crisp custom vector speaker icon with optional mute slash (no Unicode emoji dependency).
pub fn paint_speaker_icon(painter: &egui::Painter, center: Pos2, muted: bool, color: Color32) {
    let stroke = Stroke::new(1.5_f32, color);
    let body = vec![
        Pos2::new(center.x - 6.0, center.y - 2.5),
        Pos2::new(center.x - 3.0, center.y - 2.5),
        Pos2::new(center.x + 1.0, center.y - 5.5),
        Pos2::new(center.x + 1.0, center.y + 5.5),
        Pos2::new(center.x - 3.0, center.y + 2.5),
        Pos2::new(center.x - 6.0, center.y + 2.5),
    ];
    painter.add(egui::Shape::convex_polygon(body, color, Stroke::NONE));

    if muted {
        paint_close_x(painter, Pos2::new(center.x + 5.0, center.y), 2.8, color);
    } else {
        painter.line_segment(
            [
                Pos2::new(center.x + 3.5, center.y - 2.6),
                Pos2::new(center.x + 4.4, center.y),
            ],
            stroke,
        );
        painter.line_segment(
            [
                Pos2::new(center.x + 4.4, center.y),
                Pos2::new(center.x + 3.5, center.y + 2.6),
            ],
            stroke,
        );
        painter.line_segment(
            [
                Pos2::new(center.x + 5.8, center.y - 4.6),
                Pos2::new(center.x + 7.2, center.y),
            ],
            stroke,
        );
        painter.line_segment(
            [
                Pos2::new(center.x + 7.2, center.y),
                Pos2::new(center.x + 5.8, center.y + 4.6),
            ],
            stroke,
        );
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserTabAction {
    None,
    Select,
    Close,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserTabStatus {
    Live,
    Connecting,
    Offline,
}

/// Chrome/Safari-style browser tab pill for each watched friend stream:
/// circular profile avatar + nickname + integrated hoverable `X` close button.
#[allow(clippy::too_many_arguments)]
pub fn browser_stream_tab(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    _id_salt: u64,
    title: &str,
    avatar_png: Option<&[u8]>,
    avatar_cache: &mut AvatarTextureCache,
    selected: bool,
    status: BrowserTabStatus,
    time: f64,
    theme: &Theme,
) -> BrowserTabAction {
    let fg = if selected {
        theme.accent_fg
    } else {
        theme.text_primary
    };
    let bg = if selected {
        theme.accent
    } else {
        theme.well
    };
    let border = if selected {
        theme.accent
    } else {
        theme.border_strong
    };

    let font = egui::FontId::proportional(12.5);
    let galley = ui.painter().layout_no_wrap(title.to_string(), font, fg);
    let avatar_d = 20.0;
    let total_w = (8.0 + avatar_d + 7.0 + galley.size().x + 8.0 + 18.0 + 7.0).max(96.0);
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(total_w, 30.0), Sense::click());
    if resp.hovered() {
        ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
    }

    let close_rect = Rect::from_center_size(
        Pos2::new(rect.right() - 15.0, rect.center().y),
        Vec2::splat(18.0),
    );
    let hover_pos = ctx.input(|i| i.pointer.hover_pos());
    let close_hovered = hover_pos.is_some_and(|p| close_rect.contains(p));

    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(15), bg);
    painter.rect_stroke(
        rect,
        CornerRadius::same(15),
        Stroke::new(1.0_f32, border),
        egui::StrokeKind::Inside,
    );

    let av_rect = Rect::from_min_size(
        Pos2::new(rect.left() + 6.0, rect.center().y - avatar_d * 0.5),
        Vec2::splat(avatar_d),
    );
    let tex = avatar_png.and_then(|png| avatar_cache.get_or_load(ctx, png));
    let initials = initials_for_name(title);
    paint_avatar_circle(painter, av_rect, tex, &initials, theme);

    let dot_pos = Pos2::new(av_rect.right() - 2.0, av_rect.bottom() - 2.0);
    painter.circle_filled(dot_pos, 4.0, bg);
    match status {
        BrowserTabStatus::Live => {
            let breath = ((time * 3.5).sin() * 0.5 + 0.5) as f32;
            painter.circle_filled(dot_pos, 2.4 + breath * 0.6, LIVE_GREEN);
        }
        BrowserTabStatus::Connecting => {
            let breath = ((time * 3.5).sin() * 0.5 + 0.5) as f32;
            painter.circle_filled(dot_pos, 2.4 + breath * 0.6, CONNECTING_YELLOW);
        }
        BrowserTabStatus::Offline => {
            painter.circle_filled(dot_pos, 2.6, theme.text_muted);
        }
    }

    painter.galley(
        Pos2::new(
            av_rect.right() + 7.0,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        fg,
    );

    if close_hovered {
        painter.circle_filled(
            close_rect.center(),
            8.5,
            if selected {
                with_alpha(theme.accent_fg, 40)
            } else {
                theme.surface_elevated
            },
        );
    }
    paint_close_x(
        painter,
        close_rect.center(),
        3.4,
        if close_hovered {
            fg
        } else {
            with_alpha(fg, 190)
        },
    );

    if resp.clicked() {
        let clicked_close = ctx
            .input(|i| i.pointer.interact_pos())
            .is_some_and(|p| close_rect.contains(p))
            || close_hovered;
        if clicked_close {
            BrowserTabAction::Close
        } else {
            BrowserTabAction::Select
        }
    } else {
        BrowserTabAction::None
    }
}
