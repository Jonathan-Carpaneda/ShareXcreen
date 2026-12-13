use eframe::egui::{self, CornerRadius, Pos2, Rect, Stroke, Vec2};
use std::collections::VecDeque;

use crate::brand::{with_alpha, Theme, LIVE_GREEN};

/// Damped harmonic spring for Apple-grade fluid motion.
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
            stiffness: 420.0,
            damping: 32.0,
        }
    }

    pub fn smooth(initial: f32) -> Self {
        Self {
            value: initial,
            velocity: 0.0,
            target: initial,
            stiffness: 220.0,
            damping: 24.0,
        }
    }

    pub fn bouncy(initial: f32) -> Self {
        Self {
            value: initial,
            velocity: 0.0,
            target: initial,
            stiffness: 320.0,
            damping: 20.0,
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

    pub fn step(&mut self, dt: f32) {
        let clamped_dt = dt.clamp(0.0001, 0.05);
        let sub_dt = clamped_dt * 0.5;
        for _ in 0..2 {
            let force = (self.target - self.value) * self.stiffness;
            let accel = force - self.velocity * self.damping;
            self.velocity += accel * sub_dt;
            self.value += self.velocity * sub_dt;
        }
        if (self.target - self.value).abs() < 0.0005 && self.velocity.abs() < 0.0005 {
            self.value = self.target;
            self.velocity = 0.0;
        }
    }

    pub fn is_settled(&self) -> bool {
        (self.target - self.value).abs() < 0.0005 && self.velocity.abs() < 0.0005
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    Info,
    Success,
    Warning,
}

/// Dynamic-Island style floating notification controller.
#[derive(Debug, Clone)]
pub struct ToastState {
    message: String,
    kind: ToastKind,
    remaining_secs: f32,
    spring: Spring,
}

impl Default for ToastState {
    fn default() -> Self {
        Self {
            message: String::new(),
            kind: ToastKind::Info,
            remaining_secs: 0.0,
            spring: Spring::bouncy(0.0),
        }
    }
}

impl ToastState {
    pub fn show(&mut self, message: impl Into<String>, kind: ToastKind, duration_secs: f32) {
        self.message = message.into();
        self.kind = kind;
        self.remaining_secs = duration_secs.max(0.2);
        self.spring.set_target(1.0);
    }

    pub fn update(&mut self, dt: f32) -> bool {
        if self.remaining_secs > 0.0 {
            self.remaining_secs = (self.remaining_secs - dt).max(0.0);
            if self.remaining_secs <= 0.0 {
                self.spring.set_target(0.0);
            }
        }
        self.spring.step(dt);
        self.remaining_secs > 0.0 || !self.spring.is_settled() || self.spring.value > 0.01
    }

    pub fn progress(&self) -> f32 {
        self.spring.value.clamp(0.0, 1.15)
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    pub fn kind(&self) -> ToastKind {
        self.kind
    }
}

#[derive(Debug, Clone)]
pub struct SparklineHistory {
    samples: VecDeque<f32>,
    capacity: usize,
}

impl SparklineHistory {
    pub fn new(capacity: usize) -> Self {
        Self {
            samples: VecDeque::with_capacity(capacity),
            capacity: capacity.max(4),
        }
    }

    pub fn push(&mut self, val: f32) {
        if self.samples.len() >= self.capacity {
            self.samples.pop_front();
        }
        self.samples.push_back(val.max(0.0));
    }

    pub fn samples(&self) -> &VecDeque<f32> {
        &self.samples
    }

    pub fn max_value(&self) -> f32 {
        self.samples
            .iter()
            .copied()
            .fold(0.0f32, f32::max)
            .max(1.0)
    }
}

pub fn paint_sparkline(
    ui: &mut egui::Ui,
    history: &SparklineHistory,
    theme: &Theme,
    height: f32,
    label: &str,
    value_text: &str,
    is_live: bool,
) {
    let desired = Vec2::new(ui.available_width().max(120.0), height);
    let (rect, _) = ui.allocate_exact_size(desired, egui::Sense::hover());

    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, CornerRadius::same(12), theme.well);
    painter.rect_stroke(
        rect,
        CornerRadius::same(12),
        Stroke::new(1.0_f32, theme.border),
        egui::StrokeKind::Inside,
    );

    let label_pos = Pos2::new(rect.left() + 10.0, rect.top() + 7.0);
    painter.text(
        label_pos,
        egui::Align2::LEFT_TOP,
        label,
        egui::FontId::proportional(11.5),
        theme.text_secondary,
    );
    painter.text(
        Pos2::new(rect.right() - 10.0, rect.top() + 6.0),
        egui::Align2::RIGHT_TOP,
        value_text,
        egui::FontId::monospace(12.5),
        theme.text_primary,
    );

    let samples = history.samples();
    if samples.len() < 2 {
        return;
    }

    let plot = Rect::from_min_max(
        Pos2::new(rect.left() + 8.0, rect.top() + 26.0),
        Pos2::new(rect.right() - 8.0, rect.bottom() - 8.0),
    );
    if plot.height() <= 4.0 || plot.width() <= 4.0 {
        return;
    }

    let max_val = history.max_value() * 1.15;
    let n = samples.len();
    let mut points = Vec::with_capacity(n);
    for (i, &val) in samples.iter().enumerate() {
        let t = i as f32 / (n - 1) as f32;
        let x = plot.left() + t * plot.width();
        let norm = (val / max_val).clamp(0.0, 1.0);
        let y = plot.bottom() - norm * plot.height();
        points.push(Pos2::new(x, y));
    }

    let stroke_col = if is_live { LIVE_GREEN } else { theme.text_primary };
    let mut mesh = egui::Mesh::default();
    let top_col = with_alpha(stroke_col, if is_live { 58 } else { 42 });
    let bot_col = with_alpha(stroke_col, 4);
    for (i, &p) in points.iter().enumerate() {
        let base_idx = (i * 2) as u32;
        mesh.colored_vertex(p, top_col);
        mesh.colored_vertex(Pos2::new(p.x, plot.bottom()), bot_col);
        if i + 1 < points.len() {
            mesh.add_triangle(base_idx, base_idx + 1, base_idx + 2);
            mesh.add_triangle(base_idx + 1, base_idx + 3, base_idx + 2);
        }
    }
    painter.add(egui::Shape::mesh(mesh));

    painter.add(egui::Shape::line(points.clone(), Stroke::new(1.8_f32, stroke_col)));
    if let Some(&last) = points.last() {
        painter.circle_filled(last, 3.0, stroke_col);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spring_converges_and_handles_large_dt() {
        let mut s = Spring::snappy(0.0);
        s.set_target(1.0);

        // Large dt spike must remain stable and bounded
        s.step(1.5);
        assert!(s.value.is_finite());
        assert!(s.value >= 0.0 && s.value < 2.0);

        // Step 120 frames at 60Hz -> converges cleanly
        for _ in 0..120 {
            s.step(1.0 / 60.0);
        }
        assert!((s.value - 1.0).abs() < 0.001);
        assert!(s.is_settled());
    }

    #[test]
    fn toast_lifecycle_animates_and_expires() {
        let mut toast = ToastState::default();
        assert!(!toast.update(0.016));

        toast.show("Convite copiado!", ToastKind::Success, 0.5);
        for _ in 0..15 {
            assert!(toast.update(0.016));
        }
        assert!(toast.progress() > 0.5);
        assert_eq!(toast.message(), "Convite copiado!");
        assert_eq!(toast.kind(), ToastKind::Success);

        // Advance past expiration and settle
        for _ in 0..120 {
            toast.update(0.016);
        }
        assert!(toast.progress() < 0.05);
    }

    #[test]
    fn sparkline_caps_capacity_and_tracks_max() {
        let mut hist = SparklineHistory::new(5);
        for i in 1..=10 {
            hist.push(i as f32 * 10.0);
        }
        assert_eq!(hist.samples().len(), 5);
        assert_eq!(*hist.samples().front().unwrap(), 60.0);
        assert_eq!(*hist.samples().back().unwrap(), 100.0);
        assert_eq!(hist.max_value(), 100.0);
    }
}
