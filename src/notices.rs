//! One short-lived status-strip notice. Render-time failures are reported once;
//! explicit actions can report the same failure again without a growing queue.
use crate::{theme, ui_probe};
use eframe::egui::{self, RichText};
use std::{
    collections::HashSet,
    hash::Hash,
    time::{Duration, Instant},
};

const ERROR_LIFETIME: Duration = Duration::from_secs(6);

#[derive(Clone)]
struct Notice {
    message: String,
    remaining: Duration,
    started: Instant,
}

impl Notice {
    fn new(message: String) -> Self {
        Self {
            message,
            remaining: ERROR_LIFETIME,
            started: Instant::now(),
        }
    }

    fn expired(&self) -> bool {
        self.time_left().is_zero()
    }

    fn time_left(&self) -> Duration {
        self.remaining.saturating_sub(self.started.elapsed())
    }
}

#[derive(Clone, Default)]
struct State {
    current: Option<Notice>,
    seen: HashSet<egui::Id>,
}

fn state_id() -> egui::Id {
    egui::Id::unique("status-notices")
}

fn message_id(message: &str) -> egui::Id {
    egui::Id::unique(("status-warning-message", message))
}

/// An action failed. Calling this again is a new attempt, with a fresh lifetime.
pub fn report(ctx: &egui::Context, message: impl Into<String>) {
    let message = message.into();
    if message.is_empty() {
        return;
    }
    eprintln!("warning: {message}");
    ctx.data_mut(|data| {
        let state = data.get_temp_mut_or_default::<State>(state_id());
        state.seen.insert(message_id(&message));
        state.current = Some(Notice::new(message));
    });
    ctx.request_repaint();
}

/// A background/render failure is consumed even when another notice occupies the
/// strip. It must never turn into a delayed warning after that notice expires.
pub fn once(ctx: &egui::Context, key: impl Hash + std::fmt::Debug, message: impl Into<String>) {
    let message = message.into();
    let show = ctx.data_mut(|data| {
        let state = data.get_temp_mut_or_default::<State>(state_id());
        let first_key = state.seen.insert(egui::Id::unique(key));
        let first_message = state.seen.insert(message_id(&message));
        first_key && first_message && state.current.is_none()
    });
    if show {
        report(ctx, message);
    }
}

/// Draw after dialogs so their backdrop cannot hide the status warning. The
/// entire area is clipped to the strip, including at narrow window widths.
pub fn show(ctx: &egui::Context, rect: egui::Rect) {
    let rect = rect.intersect(ctx.content_rect());
    // A pointer left over the strip must not keep a warning alive.
    let current = ctx.data_mut(|data| {
        let state = data.get_temp_mut_or_default::<State>(state_id());
        if state.current.as_ref().is_some_and(Notice::expired) {
            state.current = None;
        }
        state.current.clone()
    });
    let Some(notice) = current else { return };
    if rect.width() < 36.0 {
        return;
    }
    let mut dismiss = false;
    let shown = egui::Area::new(egui::Id::unique("status-warning"))
        .order(egui::Order::Tooltip)
        .constrain(false)
        .fixed_pos(egui::pos2(rect.left(), rect.center().y - 10.0))
        .show(ctx, |ui| {
            ui.set_clip_rect(rect);
            ui.set_max_size(egui::vec2(rect.width(), 20.0));
            ui.spacing_mut().button_padding = egui::vec2(theme::space::XS, 0.0);
            ui.spacing_mut().interact_size.y = 18.0;
            ui.horizontal(|ui| {
                ui.add(
                    theme::icon_image(theme::Icon::CalloutWarning, ui.visuals().warn_fg_color)
                        .fit_to_exact_size(egui::vec2(12.0, 12.0)),
                );
                // Leave space for the close button.
                let width = (rect.width() - 48.0).clamp(12.0, 460.0);
                let line = notice.message.lines().next().unwrap_or_default();
                let label = ui
                    .add_sized(
                        egui::vec2(width, 18.0),
                        egui::Label::new(RichText::new(line).size(11.0))
                            .halign(egui::Align::Min)
                            .truncate(),
                    )
                    .on_hover_text(&notice.message);
                ui_probe::record(ctx, "error-notice", label.rect.intersect(rect));
                ui_probe::record(
                    ctx,
                    format!("error-message:{}", notice.message),
                    label.rect.intersect(rect),
                );
                let close = ui
                    .add_sized(
                        egui::Vec2::splat(18.0),
                        egui::Button::image(
                            theme::icon_image(theme::Icon::Close, ui.visuals().weak_text_color())
                                .fit_to_exact_size(egui::Vec2::splat(12.0)),
                        )
                        .frame(false),
                    )
                    .on_hover_text("Dismiss notice");
                ui_probe::record(ctx, "error-dismiss", close.rect.intersect(rect));
                dismiss = close.clicked();
            });
        });
    ui_probe::record(ctx, "error-strip", shown.response.rect);
    let repaint = ctx.data_mut(|data| {
        let state = data.get_temp_mut_or_default::<State>(state_id());
        if dismiss {
            state.current = None;
            Some(Duration::ZERO)
        } else {
            state.current.as_ref().map(Notice::time_left)
        }
    });
    if let Some(after) = repaint {
        ctx.request_repaint_after(after);
    }
}
