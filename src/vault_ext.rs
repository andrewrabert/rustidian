//! `egui` wake adapter for `rustidian_core::vault::Document`.

use std::sync::Arc;

/// Extension methods adapting `rustidian_core::vault::Document` to `egui::Context`.
pub trait DocumentExt {
    fn request_contents(&self, ctx: &egui::Context);
}

impl DocumentExt for rustidian_core::vault::Document {
    fn request_contents(&self, ctx: &egui::Context) {
        let ctx = ctx.clone();
        self.request_contents_with_wake(Some(Arc::new(move || ctx.request_repaint())));
    }
}
