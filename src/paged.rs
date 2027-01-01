//! Headless paged file loading from `rustidian-core`, plus the `egui`-scheduled
//! quick-open page-cache prefetch helper.

pub use rustidian_core::paged::*;

/// Warm just the start of a likely next file in the operating system's cache.
/// The actual open still validates its path and reads current bytes.
#[cfg(target_os = "linux")]
pub fn prefetch(ctx: &egui::Context, vault: &crate::vault::Vault, path: &std::path::Path) {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;
    use web_time::Instant;

    // Ignore passing keystrokes. Issue one hint for the settled selection.
    type Hint = (u64, PathBuf, Option<Instant>);
    let id = egui::Id::unique("quick-open-prefetch");
    let now = Instant::now();
    match ctx.data(|data| data.get_temp::<Hint>(id)) {
        Some((revision, selected, due)) if revision == vault.revision() && selected == path => {
            let Some(deadline) = due else { return };
            if let Some(left) = deadline.checked_duration_since(now) {
                ctx.request_repaint_after(left);
                return;
            }
        }
        _ => {
            let delay = Duration::from_millis(150);
            ctx.data_mut(|data| {
                data.insert_temp::<Hint>(id, (vault.revision(), path.to_owned(), Some(now + delay)))
            });
            ctx.request_repaint_after(delay);
            return;
        }
    }
    ctx.data_mut(|data| data.insert_temp::<Hint>(id, (vault.revision(), path.to_owned(), None)));
    let root = vault.root.clone();
    let path = path.to_owned();
    static BUSY: AtomicBool = AtomicBool::new(false);
    if BUSY.swap(true, Ordering::AcqRel) {
        return;
    }
    if std::thread::Builder::new()
        .name("rustidian-prefetch".into())
        .spawn(move || {
            rustidian_core::paged::prefetch_file_head(&root, &path);
            BUSY.store(false, Ordering::Release);
        })
        .is_err()
    {
        BUSY.store(false, Ordering::Release);
    }
}
