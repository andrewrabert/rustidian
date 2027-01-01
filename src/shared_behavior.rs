//! Shared framework-neutral rules from `rustidian-core`, plus `egui` row-reveal
//! helpers.

pub use rustidian_core::shared_behavior::*;

/// The nearest-edge alignment needed to reveal a row, or none when it is
/// already fully visible. Centring is never used for reveal.
pub fn reveal_alignment(
    row: eframe::egui::Rect,
    view: eframe::egui::Rect,
) -> Option<eframe::egui::Align> {
    if row.top() < view.top() {
        Some(eframe::egui::Align::Min)
    } else if row.bottom() > view.bottom() {
        Some(eframe::egui::Align::Max)
    } else {
        None
    }
}

/// Reveal a row with the smallest scroll that makes it visible.
pub fn reveal_row(row: &eframe::egui::Response, clip: eframe::egui::Rect) {
    if let Some(align) = reveal_alignment(row.rect, clip) {
        row.scroll_to_me(Some(align));
    }
}
