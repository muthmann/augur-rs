use std::collections::VecDeque;
use std::time::{Duration, Instant};

use egui::{Color32, CornerRadius, FontId, Rect, Stroke, Vec2};

/// A single toast notification.
#[derive(Debug, Clone)]
pub struct Toast {
    pub message: String,
    pub tone: ToastTone,
    pub created_at: Instant,
}

impl Toast {
    /// Long enough to read it. Problems stay longer: they come unexpected.
    fn lifetime(&self) -> Duration {
        let reading = Duration::from_millis(1_500 + 70 * self.message.chars().count() as u64);
        match self.tone {
            ToastTone::Info | ToastTone::Success => reading.max(Duration::from_secs(4)),
            ToastTone::Warn | ToastTone::Error => reading.max(Duration::from_secs(8)),
        }
    }
}

/// Tone for the toast left-border accent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastTone {
    Info,
    Warn,
    Error,
    Success,
}

impl ToastTone {
    fn border_color(self, visuals: &egui::Visuals) -> Color32 {
        let palette = crate::theme::palette_for_visuals(visuals);
        match self {
            ToastTone::Info => palette.status_info,
            ToastTone::Warn => palette.status_warn,
            ToastTone::Error => palette.status_error,
            ToastTone::Success => palette.status_success,
        }
    }
}

/// Toast notification manager. Displayed as a bottom-right fixed stack.
#[derive(Debug, Default)]
pub struct ToastQueue {
    toasts: VecDeque<Toast>,
}

impl ToastQueue {
    const MAX_TOASTS: usize = 5;
    /// Clear of the status line and the replay controls.
    const BOTTOM_MARGIN: f32 = 84.0;

    pub fn push(&mut self, message: impl Into<String>, tone: ToastTone) {
        self.toasts.push_back(Toast {
            message: message.into(),
            tone,
            created_at: Instant::now(),
        });
        while self.toasts.len() > Self::MAX_TOASTS {
            self.toasts.pop_front();
        }
    }

    /// Render the toast stack in the bottom-right corner.
    pub fn show(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        self.toasts
            .retain(|toast| now.duration_since(toast.created_at) < toast.lifetime());

        if self.toasts.is_empty() {
            return;
        }

        let screen = ctx.viewport_rect();
        let margin = 16.0;
        let toast_width = 320.0;
        let toast_padding_x = 12.0;
        let toast_padding_y = 7.0;
        let gap = 6.0;
        let border_left = 3.0;

        let mut bottom_right = egui::pos2(
            screen.right() - margin,
            screen.bottom() - Self::BOTTOM_MARGIN,
        );

        // Render from bottom to top so the newest toast is at the bottom.
        for toast in self.toasts.iter().rev() {
            let palette = crate::theme::palette_for_visuals(&ctx.style_of(ctx.theme()).visuals);
            let font = FontId::proportional(12.5);
            let galley = ctx.fonts_mut(|f| {
                f.layout(
                    toast.message.clone(),
                    font,
                    palette.fg_1,
                    toast_width - toast_padding_x * 2.0 - border_left,
                )
            });
            let text_size = galley.size();
            let toast_height = text_size.y + toast_padding_y * 2.0;
            let toast_rect = Rect::from_min_size(
                egui::pos2(bottom_right.x - toast_width, bottom_right.y - toast_height),
                Vec2::new(toast_width, toast_height),
            );

            let painter = ctx.layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                egui::Id::new("toast_stack"),
            ));

            // Background fill
            painter.rect_filled(
                toast_rect,
                CornerRadius::same(crate::theme::radius::R_2),
                palette.bg_1,
            );
            // Border
            painter.rect_stroke(
                toast_rect,
                CornerRadius::same(crate::theme::radius::R_2),
                Stroke::new(1.0, palette.line),
                egui::StrokeKind::Middle,
            );
            // Left accent border
            let accent_rect =
                Rect::from_min_size(toast_rect.min, Vec2::new(border_left, toast_rect.height()));
            painter.rect_filled(
                accent_rect,
                CornerRadius {
                    nw: crate::theme::radius::R_2,
                    sw: crate::theme::radius::R_2,
                    ne: 0,
                    se: 0,
                },
                toast.tone.border_color(&ctx.style_of(ctx.theme()).visuals),
            );
            // Text
            let text_pos = egui::pos2(
                toast_rect.left() + toast_padding_x + border_left,
                toast_rect.top() + toast_padding_y,
            );
            painter.galley(text_pos, galley, palette.fg_1);

            bottom_right.y -= toast_height + gap;
        }
    }
}
